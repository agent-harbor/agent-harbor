/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared types, sweep-line zero-overlap verifier, and cubic Bézier helpers for
 * the four deterministic spatial layout engines (`ICSR-AREQ6`, §5.3).
 */

import type { ReplayManifest } from '../codec/manifest';
import {
  rectsIntersect,
  type PositionedPane,
  type WorldPoint,
  type WorldRect,
} from '../engine/camera';

export type LayoutMode = 'milestone_cluster' | 'host_grid' | 'hierarchy_tree' | 'timeline_spiral';

export const ALL_LAYOUT_MODES: readonly LayoutMode[] = [
  'milestone_cluster',
  'host_grid',
  'hierarchy_tree',
  'timeline_spiral',
] as const;

export interface LayoutPositionedPane extends PositionedPane {
  /** Cluster or host lane identifier that owns this pane (when applicable). */
  clusterId?: string;
  /** Associated parent→child spawn edge identifier (in `hierarchy_tree`). */
  parentEdgeId?: string;
  /** Depth in the hierarchy forest (0 = root). */
  depth?: number;
  /** 0-based track or lane index. */
  laneIndex?: number;
}

export interface ClusterHalo {
  readonly id: string;
  readonly kind: 'milestone' | 'host';
  readonly label: string;
  readonly subtitle?: string;
  readonly color: string;
  readonly rect: WorldRect;
  readonly headerHeight: number;
  readonly sessionIds: readonly string[];
  readonly startMs?: number;
  readonly endMs?: number;
}

export interface SpawnEdge {
  readonly id: string;
  readonly parentSessionId: string;
  readonly childSessionId: string;
  readonly p0: WorldPoint;
  readonly p1: WorldPoint;
  readonly p2: WorldPoint;
  readonly p3: WorldPoint;
  /** Normalized spawn timestamp of the child session (ms). */
  readonly spawnTsMs: number;
}

export interface TimeRingContour {
  readonly cx: number;
  readonly cy: number;
  readonly radius: number;
  readonly elapsedMs: number;
  readonly label: string;
}

export interface LayoutOptions {
  /** Minimum world-unit spacing between adjacent panes (default: 40). */
  gutter?: number;
  /** Padding around panes inside milestone cluster halos (default: 48). */
  clusterPadding?: number;
  /** Inter-cluster margin in world units (default: 180 per §5.3). */
  clusterMargin?: number;
  /** Inter-lane margin for host_grid in world units (default: 140). */
  hostLaneMargin?: number;
  /** Switch host_grid from horizontal swimlanes to 2D grid tiles when hosts > threshold (default: 8). */
  hostTileThreshold?: number;
  /** Horizontal gap between sibling subtrees in hierarchy_tree (default: 48). */
  treeSiblingGap?: number;
  /** Vertical gap between parent bottom and child top in hierarchy_tree (default: 140). */
  treeLevelGap?: number;
  /** Gap between separate root trees in hierarchy_tree forest (default: 180). */
  treeForestGap?: number;
  /** Wrap pure-leaf children into a balanced multi-row grid when direct leaf count exceeds this threshold (default: 10). */
  treeLeafWrapThreshold?: number;
  /** Archimedean spiral spacing factor in timeline_spiral (default: 40). */
  spiralGutter?: number;
}

export interface SpatialLayoutResult {
  readonly mode: LayoutMode;
  readonly panes: Map<string, LayoutPositionedPane>;
  readonly bounds: WorldRect;
  readonly clusters: readonly ClusterHalo[];
  readonly edges: readonly SpawnEdge[];
  readonly timeRings: readonly TimeRingContour[];
}

export interface OverlapPair {
  readonly a: string;
  readonly b: string;
}

export interface OverlapCheckResult {
  readonly valid: boolean;
  readonly overlaps: readonly OverlapPair[];
}

/** Deterministic fallback palette for milestones/hosts without explicit colors. */
export const FALLBACK_CLUSTER_COLORS: readonly string[] = [
  '#3B82F6', // cobalt
  '#10B981', // emerald
  '#A855F7', // purple
  '#F59E0B', // amber
  '#06B6D4', // cyan
  '#EC4899', // pink
  '#6366F1', // indigo
  '#14B8A6', // teal
];

/**
 * Deterministic color selection for a milestone or host index.
 */
export function pickClusterColor(index: number): string {
  const len = FALLBACK_CLUSTER_COLORS.length;
  return FALLBACK_CLUSTER_COLORS[((index % len) + len) % len]!;
}

/**
 * Compute the tight bounding box enclosing all panes and optional cluster halos.
 */
export function computeUnionBounds(
  panes: Iterable<WorldRect>,
  clusters: readonly ClusterHalo[] = [],
): WorldRect {
  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;

  const include = (r: WorldRect) => {
    if (r.x < minX) minX = r.x;
    if (r.y < minY) minY = r.y;
    if (r.x + r.width > maxX) maxX = r.x + r.width;
    if (r.y + r.height > maxY) maxY = r.y + r.height;
  };

  for (const p of panes) {
    include(p);
  }
  for (const c of clusters) {
    include(c.rect);
  }

  if (!Number.isFinite(minX)) {
    return { x: 0, y: 0, width: 0, height: 0 };
  }
  return {
    x: minX,
    y: minY,
    width: Math.max(0, maxX - minX),
    height: Math.max(0, maxY - minY),
  };
}

function isPaneMap(
  input: Iterable<PositionedPane> | ReadonlyMap<string, PositionedPane>,
): input is ReadonlyMap<string, PositionedPane> {
  return (
    input instanceof Map ||
    (typeof input === 'object' &&
      input !== null &&
      typeof (input as ReadonlyMap<string, PositionedPane>).get === 'function' &&
      typeof (input as ReadonlyMap<string, PositionedPane>).values === 'function')
  );
}

/**
 * Deterministic sweep-line bounding-box overlap verifier (`O(N log N + k)`).
 * Reports every overlapping pair of positioned panes using strict interior
 * intersection (`rectsIntersect`).
 */
export function verifyNoOverlaps(
  panes: Iterable<PositionedPane> | ReadonlyMap<string, PositionedPane>,
): OverlapCheckResult {
  const list: PositionedPane[] = isPaneMap(panes) ? Array.from(panes.values()) : Array.from(panes);

  if (list.length <= 1) {
    return { valid: true, overlaps: [] };
  }

  list.sort((a, b) => a.x - b.x || a.y - b.y || a.sessionId.localeCompare(b.sessionId));

  const active: PositionedPane[] = [];
  const overlaps: OverlapPair[] = [];

  for (let i = 0; i < list.length; i++) {
    const cur = list[i]!;
    // Remove panes whose right edge is <= cur.x (cannot intersect cur or any later pane).
    let write = 0;
    for (let j = 0; j < active.length; j++) {
      const candidate = active[j]!;
      if (candidate.x + candidate.width > cur.x) {
        active[write++] = candidate;
      }
    }
    active.length = write;

    for (let j = 0; j < active.length; j++) {
      const other = active[j]!;
      if (rectsIntersect(other, cur)) {
        const a = other.sessionId <= cur.sessionId ? other.sessionId : cur.sessionId;
        const b = other.sessionId <= cur.sessionId ? cur.sessionId : other.sessionId;
        overlaps.push({ a, b });
      }
    }

    active.push(cur);
  }

  return {
    valid: overlaps.length === 0,
    overlaps,
  };
}

/**
 * Evaluate a cubic Bézier curve at parameter `t ∈ [0, 1]`.
 */
export function evaluateCubicBezier(edge: SpawnEdge, t: number): WorldPoint {
  const u = Math.min(1, Math.max(0, t));
  const inv = 1 - u;
  const inv2 = inv * inv;
  const inv3 = inv2 * inv;
  const u2 = u * u;
  const u3 = u2 * u;

  return {
    x: inv3 * edge.p0.x + 3 * inv2 * u * edge.p1.x + 3 * inv * u2 * edge.p2.x + u3 * edge.p3.x,
    y: inv3 * edge.p0.y + 3 * inv2 * u * edge.p1.y + 3 * inv * u2 * edge.p2.y + u3 * edge.p3.y,
  };
}

/**
 * Evaluate the first derivative (tangent vector) of a cubic Bézier curve at `t ∈ [0, 1]`.
 */
export function evaluateCubicBezierTangent(edge: SpawnEdge, t: number): WorldPoint {
  const u = Math.min(1, Math.max(0, t));
  const inv = 1 - u;
  return {
    x:
      3 * inv * inv * (edge.p1.x - edge.p0.x) +
      6 * inv * u * (edge.p2.x - edge.p1.x) +
      3 * u * u * (edge.p3.x - edge.p2.x),
    y:
      3 * inv * inv * (edge.p1.y - edge.p0.y) +
      6 * inv * u * (edge.p2.y - edge.p1.y) +
      3 * u * u * (edge.p3.y - edge.p2.y),
  };
}

/**
 * Sample a cubic Bézier edge into `segments + 1` points from `p0` to `p3`.
 */
export function sampleCubicBezier(edge: SpawnEdge, segments = 24): WorldPoint[] {
  const count = Math.max(2, Math.floor(segments));
  const pts: WorldPoint[] = new Array<WorldPoint>(count + 1);
  for (let i = 0; i <= count; i++) {
    pts[i] = evaluateCubicBezier(edge, i / count);
  }
  return pts;
}

/**
 * Build a smooth S-curve cubic Bézier spawn edge connecting parent bottom-center
 * to child top-center.
 */
export function buildSpawnEdge(
  parent: PositionedPane,
  child: PositionedPane,
  spawnTsMs: number,
): SpawnEdge {
  const p0: WorldPoint = {
    x: parent.x + parent.width / 2,
    y: parent.y + parent.height,
  };
  const p3: WorldPoint = {
    x: child.x + child.width / 2,
    y: child.y,
  };
  const dy = Math.max(48, Math.abs(p3.y - p0.y) * 0.5);
  const sign = p3.y >= p0.y ? 1 : -1;
  return {
    id: `${parent.sessionId}->${child.sessionId}`,
    parentSessionId: parent.sessionId,
    childSessionId: child.sessionId,
    p0,
    p1: { x: p0.x, y: p0.y + sign * dy },
    p2: { x: p3.x, y: p3.y - sign * dy },
    p3,
    spawnTsMs,
  };
}

/** Convenience signature matching `CanvasReplayScene`'s `LayoutProvider`. */
export type SpatialLayoutEngine = (
  manifest: ReplayManifest,
  options?: LayoutOptions,
) => SpatialLayoutResult;
