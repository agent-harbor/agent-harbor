/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `timeline_spiral` deterministic spatial layout (§5.3, `ICSR-AREQ6`):
 *   - Sorts all sessions chronologically by `(started_at_ms, session_id)`
 *   - Places each pane at the closest unoccupied position along an Archimedean
 *     spiral centered at `(0, 0)` using spatial-hash collision checks with a
 *     configurable gutter (default: `40` world units)
 *   - Emits subtle radial elapsed-time contour rings (`TimeRingContour[]`).
 */

import type { ReplayManifest } from '../codec/manifest';
import { computePaneWorldSize, type WorldRect } from '../engine/camera';
import {
  computeUnionBounds,
  type LayoutOptions,
  type LayoutPositionedPane,
  type SpatialLayoutResult,
  type TimeRingContour,
} from './types';

const DEFAULT_SPIRAL_GUTTER = 40;

class PackingSpatialHash {
  private readonly cellSize: number;
  private readonly buckets = new Map<string, WorldRect[]>();

  constructor(cellSize: number) {
    this.cellSize = Math.max(128, cellSize);
  }

  insert(rect: WorldRect): void {
    const minCx = Math.floor(rect.x / this.cellSize);
    const maxCx = Math.floor((rect.x + rect.width) / this.cellSize);
    const minCy = Math.floor(rect.y / this.cellSize);
    const maxCy = Math.floor((rect.y + rect.height) / this.cellSize);
    for (let cy = minCy; cy <= maxCy; cy++) {
      for (let cx = minCx; cx <= maxCx; cx++) {
        const key = `${cx},${cy}`;
        let bucket = this.buckets.get(key);
        if (!bucket) {
          bucket = [];
          this.buckets.set(key, bucket);
        }
        bucket.push(rect);
      }
    }
  }

  /**
   * Returns `true` if `candidate` (inflated by `gutter` on every side) intersects
   * any previously inserted rectangle.
   */
  collides(candidate: WorldRect, gutter: number): boolean {
    const qx0 = candidate.x - gutter;
    const qy0 = candidate.y - gutter;
    const qx1 = candidate.x + candidate.width + gutter;
    const qy1 = candidate.y + candidate.height + gutter;

    const minCx = Math.floor(qx0 / this.cellSize);
    const maxCx = Math.floor(qx1 / this.cellSize);
    const minCy = Math.floor(qy0 / this.cellSize);
    const maxCy = Math.floor(qy1 / this.cellSize);

    for (let cy = minCy; cy <= maxCy; cy++) {
      for (let cx = minCx; cx <= maxCx; cx++) {
        const bucket = this.buckets.get(`${cx},${cy}`);
        if (!bucket) continue;
        for (let i = 0; i < bucket.length; i++) {
          const other = bucket[i]!;
          if (
            qx0 < other.x + other.width &&
            qx1 > other.x &&
            qy0 < other.y + other.height &&
            qy1 > other.y
          ) {
            return true;
          }
        }
      }
    }
    return false;
  }
}

function formatRingElapsedLabel(elapsedMs: number): string {
  const totalSec = Math.max(0, Math.round(elapsedMs / 1000));
  if (totalSec < 60) return `+${totalSec}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  if (mins < 60) {
    return secs === 0 ? `+${mins}m` : `+${mins}m ${secs}s`;
  }
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  return remMins === 0 ? `+${hrs}h` : `+${hrs}h ${remMins}m`;
}

/**
 * Compute the deterministic non-overlapping `timeline_spiral` spatial layout.
 */
export function computeTimelineSpiralLayout(
  manifest: ReplayManifest,
  options: LayoutOptions = {},
): SpatialLayoutResult {
  const gutter = Math.max(8, options.spiralGutter ?? options.gutter ?? DEFAULT_SPIRAL_GUTTER);
  const panes = new Map<string, LayoutPositionedPane>();
  const timeRings: TimeRingContour[] = [];

  if (manifest.sessions.length === 0) {
    return {
      mode: 'timeline_spiral',
      panes,
      bounds: { x: 0, y: 0, width: 0, height: 0 },
      clusters: [],
      edges: [],
      timeRings,
    };
  }

  const sorted = manifest.sessions
    .slice()
    .sort((a, b) => a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id));

  const sizes = sorted.map(s => computePaneWorldSize(s.initial_cols, s.initial_rows));

  let avgW = 0;
  let avgH = 0;
  for (const sz of sizes) {
    avgW += sz.width;
    avgH += sz.height;
  }
  avgW /= sizes.length;
  avgH /= sizes.length;

  const spatialHash = new PackingSpatialHash(Math.max(512, Math.ceil(Math.max(avgW, avgH) * 1.25)));

  // Radial growth per revolution: ~0.72 * average diagonal so rings pack densely without gaps.
  const radialStepPerTurn = Math.max(240, Math.min(avgW, avgH) + gutter * 2);
  const spiralB = radialStepPerTurn / (Math.PI * 2);
  const arcStep = Math.max(48, Math.min(avgW, avgH) * 0.25);

  let frontierTheta = 0;
  let maxPlacedRadius = 0;

  for (let i = 0; i < sorted.length; i++) {
    const session = sorted[i]!;
    const sz = sizes[i]!;

    if (i === 0) {
      const rect: WorldRect = {
        x: Math.round(-sz.width / 2),
        y: Math.round(-sz.height / 2),
        width: sz.width,
        height: sz.height,
      };
      spatialHash.insert(rect);
      panes.set(session.session_id, {
        sessionId: session.session_id,
        ...rect,
      });
      maxPlacedRadius = Math.hypot(sz.width / 2, sz.height / 2);
      continue;
    }

    // Back off slightly from previous placed angle so newly available spiral pockets fill tightly,
    // while keeping total search work O(N) even for 250+ sessions.
    let theta = Math.max(0.25, frontierTheta - Math.PI * 1.75);
    let placedRect: WorldRect | null = null;

    // Deterministic upper bound on steps guarantees termination even for pathological inputs.
    for (let step = 0; step < 25000; step++) {
      const r = spiralB * theta;
      const cx = r * Math.cos(theta);
      const cy = r * Math.sin(theta);
      const candidate: WorldRect = {
        x: Math.round(cx - sz.width / 2),
        y: Math.round(cy - sz.height / 2),
        width: sz.width,
        height: sz.height,
      };

      if (!spatialHash.collides(candidate, gutter)) {
        placedRect = candidate;
        frontierTheta = Math.max(frontierTheta, theta);
        break;
      }

      const dTheta = Math.min(0.45, arcStep / Math.max(r, radialStepPerTurn * 0.45));
      theta += dTheta;
    }

    if (!placedRect) {
      // Safe deterministic fallback far outside current maxPlacedRadius.
      const fallbackRadius = maxPlacedRadius + Math.hypot(sz.width, sz.height) + gutter * 2;
      placedRect = {
        x: Math.round(fallbackRadius - sz.width / 2),
        y: Math.round(-sz.height / 2),
        width: sz.width,
        height: sz.height,
      };
    }

    spatialHash.insert(placedRect);
    panes.set(session.session_id, {
      sessionId: session.session_id,
      ...placedRect,
    });

    const farCornerDist = Math.max(
      Math.hypot(placedRect.x, placedRect.y),
      Math.hypot(placedRect.x + placedRect.width, placedRect.y),
      Math.hypot(placedRect.x, placedRect.y + placedRect.height),
      Math.hypot(placedRect.x + placedRect.width, placedRect.y + placedRect.height),
    );
    if (farCornerDist > maxPlacedRadius) {
      maxPlacedRadius = farCornerDist;
    }
  }

  // Emit 4 concentric elapsed-time contour rings from canvas origin.
  const totalDurationMs = Math.max(1000, manifest.time_range.duration_ms);
  const ringCount = Math.min(5, Math.max(2, Math.ceil(sorted.length / 40)));
  for (let rIdx = 1; rIdx <= ringCount; rIdx++) {
    const frac = rIdx / ringCount;
    const radius = Math.round(maxPlacedRadius * frac);
    const elapsedMs = Math.round(totalDurationMs * frac);
    if (radius > 0) {
      timeRings.push({
        cx: 0,
        cy: 0,
        radius,
        elapsedMs,
        label: formatRingElapsedLabel(elapsedMs),
      });
    }
  }

  return {
    mode: 'timeline_spiral',
    panes,
    bounds: computeUnionBounds(panes.values()),
    clusters: [],
    edges: [],
    timeRings,
  };
}
