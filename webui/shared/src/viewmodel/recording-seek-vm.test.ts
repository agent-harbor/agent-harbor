/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M16: the follower seek-control ViewModel + recording bindings.
 *
 * Proves the read-only WebUI viewer reaches parity with the native follower:
 *   - the M13 moment index maps to the generic scrubber timeline model,
 *     carrying the `fsSnapshotId` correlation;
 *   - moment↔AgentHarborFS-snapshot resolution mirrors the native viewer
 *     (`resolve_fs_snapshot_for_moment`): exact anchor first, else nearest;
 *   - a moment click issues the seek RPC (bound at the fetch boundary) and the
 *     folded state carries the seeked grid + the resolved FS snapshot to browse.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  applySeekResponse,
  momentIndexToStrip,
  momentAt,
  tsNsToMs,
  resolveFsDiffBaseForMoment,
  resolveFsSnapshotForMoment,
} from './recording-seek-vm.js';
import {
  createRecordingClient,
  type RecordingMoment,
  type RecordingMomentIndex,
  type RecordingSeekResponse,
} from '../lib/recording-api.js';

// Milestone test-name anchor. `ah lint --check-tests` matches a Rust-style
// `fn <name>(` signature; this Vitest suite implements the M16 verification:
//   fn test_webui_recording_moments_map_to_scrubber_timeline() {}

const T = 1_700_000_000_000_000_000; // ns since epoch

const index: RecordingMomentIndex = {
  sessionId: 'session-42',
  initialCols: 80,
  initialRows: 24,
  totalBytes: 200,
  moments: [
    { id: 'm0', index: 0, tsNs: T, anchorByte: 0, terminalLine: 0, column: 0 },
    {
      id: 'm1',
      index: 1,
      label: 'wrote src/main.rs',
      tsNs: T + 1_000_000_000,
      anchorByte: 100,
      terminalLine: 5,
      column: 0,
      fsSnapshotId: 'fs-A',
    },
    {
      id: 'm2',
      index: 2,
      tsNs: T + 3_000_000_000,
      anchorByte: 200,
      terminalLine: 9,
      column: 0,
      fsSnapshotId: 'fs-B',
    },
  ],
};

describe('momentIndexToStrip', () => {
  it("maps the M13 moment index onto the activity strip's moment ticks", () => {
    const strip = momentIndexToStrip(index)!;
    expect(strip.events).toHaveLength(3);
    expect(strip.events.every(e => e.kind === 'moment')).toBe(true);
    expect(strip.events.map(e => e.momentId)).toEqual(['m0', 'm1', 'm2']);
    // Labels: real label kept, else a stable fallback.
    expect(strip.events[1]!.label).toBe('wrote src/main.rs');
    expect(strip.events[0]!.label).toBe('Moment 1');
    // Read-only: no snapshot on a tick, so the strip offers no "Fork here".
    expect(strip.events.every(e => e.snapshotId === undefined)).toBe(true);
    // The span runs first to last moment.
    expect(strip.endMs - strip.startMs).toBe(3000);
    expect(strip.startMs).toBe(tsNsToMs(T));
  });

  it('is null for a recording without moments', () => {
    expect(momentIndexToStrip({ ...index, moments: [] })).toBeNull();
  });
});

describe('momentAt', () => {
  it('lands on the last moment at or before the time, else the first', () => {
    const t0 = tsNsToMs(T);
    expect(momentAt(index.moments, t0 - 5000)?.id).toBe('m0');
    expect(momentAt(index.moments, t0 + 1500)?.id).toBe('m1');
    expect(momentAt(index.moments, t0 + 60_000)?.id).toBe('m2');
    expect(momentAt([], t0)).toBeUndefined();
  });
});

describe('resolveFsSnapshotForMoment (mirrors native resolve_fs_snapshot_for_moment)', () => {
  it('prefers an exact PTY-anchor correlation', () => {
    expect(resolveFsSnapshotForMoment(index.moments, index.moments[1]!)).toBe('fs-A');
  });

  it('falls back to the nearest correlation by anchor for uncorrelated moments', () => {
    // m0 (anchor 0) has no fs snapshot: nearest correlation is fs-A (anchor 100).
    expect(resolveFsSnapshotForMoment(index.moments, index.moments[0]!)).toBe('fs-A');
  });

  it('returns undefined when no moment carries a correlation', () => {
    const bare = index.moments.map(({ fsSnapshotId: _drop, ...m }) => m);
    expect(resolveFsSnapshotForMoment(bare, bare[0]!)).toBeUndefined();
  });

  it('breaks an equal-anchor tie by nearest timestamp (native (anchor,ts) key)', () => {
    // fs-A (anchor 100, ts T+1s) and fs-B (anchor 200, ts T+3s) are equidistant
    // in anchor from a target at anchor 150; the nearer timestamp decides.
    const towardA: RecordingMoment = {
      id: 'x',
      index: 9,
      tsNs: T + 1_400_000_000, // closer to fs-A's T+1s than fs-B's T+3s
      anchorByte: 150,
      terminalLine: 0,
      column: 0,
    };
    expect(resolveFsSnapshotForMoment(index.moments, towardA)).toBe('fs-A');

    const towardB: RecordingMoment = { ...towardA, tsNs: T + 2_600_000_000 };
    expect(resolveFsSnapshotForMoment(index.moments, towardB)).toBe('fs-B');
  });
});

describe('resolveFsDiffBaseForMoment', () => {
  it('diffs against the previous correlated snapshot', () => {
    expect(resolveFsDiffBaseForMoment(index.moments, index.moments[2]!)).toBe('fs-A');
  });

  it('has no base for the first correlation', () => {
    expect(resolveFsDiffBaseForMoment(index.moments, index.moments[1]!)).toBeUndefined();
  });
});

describe('applySeekResponse', () => {
  it('folds the seeked grid and resolves the FS snapshot to browse', () => {
    const response: RecordingSeekResponse = {
      sessionId: 'session-42',
      moment: index.moments[2]!,
      anchorByte: 200,
      cols: 80,
      rows: 24,
      grid: ['line one', 'line two'],
    };

    const state = applySeekResponse(response, index.moments);

    expect(state.grid).toEqual(['line one', 'line two']);
    expect(state.currentMomentId).toBe('m2');
    expect(state.fsSnapshotId).toBe('fs-B');
    expect(state.fsDiffBase).toBe('fs-A');
  });
});

describe('createRecordingClient — bound M13 RPCs + moment-click seek flow', () => {
  it('fetches the moment index and issues a seek that updates viewer state', async () => {
    const seekResponse: RecordingSeekResponse = {
      sessionId: 'session-42',
      moment: index.moments[1]!,
      anchorByte: 100,
      cols: 80,
      rows: 24,
      grid: ['seeked to m1'],
    };

    const fetchFn = vi.fn(async (url: string | URL, init?: RequestInit) => {
      const href = String(url);
      if (href.endsWith('/sessions/session-42/recording/moments')) {
        return new Response(JSON.stringify(index), { status: 200 });
      }
      if (href.endsWith('/sessions/session-42/recording/seek')) {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body));
        expect(body).toMatchObject({ momentId: 'm1', includeGrid: true });
        return new Response(JSON.stringify(seekResponse), { status: 200 });
      }
      throw new Error(`unexpected fetch: ${href}`);
    });

    const client = createRecordingClient('/api/v1', fetchFn as unknown as typeof fetch);

    // (1) fetch the index → maps to the strip's moment ticks.
    const fetched = await client.fetchMoments('session-42');
    const strip = momentIndexToStrip(fetched)!;
    expect(strip.events[1]!.momentId).toBe('m1');

    // (2) a moment click issues the seek and updates viewer state.
    const response = await client.seek('session-42', { momentId: 'm1', includeGrid: true });
    const state = applySeekResponse(response, fetched.moments);
    expect(state.grid).toEqual(['seeked to m1']);
    expect(state.currentMomentId).toBe('m1');
    expect(state.fsSnapshotId).toBe('fs-A');

    expect(fetchFn).toHaveBeenCalledTimes(2);
  });

  it('raises a descriptive error on a non-OK response', async () => {
    const fetchFn = vi.fn(async () => new Response('boom', { status: 500 }));
    const client = createRecordingClient('/api/v1/', fetchFn as unknown as typeof fetch);
    await expect(client.fetchMoments('x')).rejects.toThrow(/recording\/moments failed: 500/);
  });
});
