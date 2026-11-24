/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The vital signs' recent history as a client records it
 * (specs/Fleet-Balance/Fleet-Summary.md § Vital signs → History): the
 * activity frames the presentation receives while it is open, one sample per
 * bucket (the bucket's last frame), for the last `windowMs`. Until the server
 * serves the activity history (the `activity-history` gap) this is all the
 * history there is, so a series starts when the page opened; the samples are
 * real frames, never interpolated. A server history, when there is one, is
 * merged in and the frames recorded since override it bucket by bucket.
 *
 * Per machine, the same buckets keep each executor's active sessions from a
 * fleet frame's `executors`.
 */

import type { SeriesPoint } from '../charts/series-geometry.js';
import type { ActivityFrame, ActivitySample } from './model.js';

export const DEFAULT_BUCKET_MS = 15_000;
export const DEFAULT_WINDOW_MS = 60 * 60 * 1000;

interface Bucket extends ActivitySample {
  devices?: Record<string, { activeAgents: number; online: boolean }>;
}

export class ActivityBuffer {
  private readonly buckets = new Map<number, Bucket>();
  /** When the first frame of this page arrived (the series' honest start). */
  firstFrameAt: number | null = null;

  constructor(
    readonly bucketMs = DEFAULT_BUCKET_MS,
    readonly windowMs = DEFAULT_WINDOW_MS,
  ) {}

  private key(t: number): number {
    return Math.floor(t / this.bucketMs) * this.bucketMs;
  }

  /**
   * Records a frame received at `at`, with the sessions waiting for input at
   * that moment (the inbox), when known.
   */
  push(frame: ActivityFrame, at: number, waiting?: number | null): void {
    if (this.firstFrameAt === null) this.firstFrameAt = at;
    const bucket: Bucket = {
      t: this.key(at),
      activeAgents: frame.activeAgents,
      tokensPerSec: frame.tokensPerSec,
      targetTokensPerSec: frame.targetTokensPerSec,
    };
    if (waiting != null) bucket.waiting = waiting;
    if (frame.executors) {
      bucket.devices = {};
      for (const e of frame.executors) {
        bucket.devices[e.deviceName] = { activeAgents: e.activeAgents, online: e.online };
      }
    }
    this.buckets.set(bucket.t, bucket);
    this.prune(at);
  }

  /** Merges server history; a bucket already recorded from a frame wins. */
  merge(samples: readonly ActivitySample[], now: number): void {
    for (const s of samples) {
      const t = this.key(s.t);
      if (!this.buckets.has(t)) this.buckets.set(t, { ...s, t });
    }
    this.prune(now);
  }

  private prune(now: number): void {
    const oldest = now - this.windowMs;
    for (const t of this.buckets.keys()) if (t < oldest) this.buckets.delete(t);
  }

  /** The samples, oldest first. */
  samples(): ActivitySample[] {
    return [...this.buckets.values()]
      .sort((a, b) => a.t - b.t)
      .map(({ t, activeAgents, tokensPerSec, targetTokensPerSec, waiting }) => ({
        t,
        activeAgents,
        tokensPerSec,
        targetTokensPerSec,
        ...(waiting !== undefined ? { waiting } : {}),
      }));
  }

  /**
   * Each machine's active sessions per bucket, oldest first; `null` in a
   * bucket where the machine was offline or not in the frame.
   */
  perDevice(): Array<{ device: string; points: SeriesPoint[] }> {
    const sorted = [...this.buckets.values()].sort((a, b) => a.t - b.t);
    const names = new Set<string>();
    for (const b of sorted) for (const n of Object.keys(b.devices ?? {})) names.add(n);
    return [...names].sort().map(device => ({
      device,
      points: sorted.map(b => {
        const d = b.devices?.[device];
        return { t: b.t, v: d && d.online ? d.activeAgents : null };
      }),
    }));
  }
}

/**
 * A series of one field of the samples, with a gap wherever consecutive
 * samples are more than two buckets apart (the page was closed, the feed
 * dropped), so a line never bridges time nobody observed.
 */
export function sampleSeries(
  samples: readonly ActivitySample[],
  field: 'activeAgents' | 'tokensPerSec' | 'targetTokensPerSec' | 'waiting',
  bucketMs = DEFAULT_BUCKET_MS,
): SeriesPoint[] {
  const out: SeriesPoint[] = [];
  let prev: number | null = null;
  for (const s of samples) {
    if (prev !== null && s.t - prev > 2 * bucketMs) out.push({ t: prev + bucketMs, v: null });
    out.push({ t: s.t, v: s[field] ?? null });
    prev = s.t;
  }
  return out;
}
