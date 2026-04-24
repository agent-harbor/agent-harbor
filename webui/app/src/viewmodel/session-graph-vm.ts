/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Graph Layout ViewModel — git-log style
 *
 * Computes a compact lane-based layout where:
 * - Left side: narrow "rail" area with dots and connection lines
 * - Right side: session description text (never overlaps with lines)
 * - Each row is a single line (~28px)
 * - Lanes are narrow (~16px) — just enough for rail indicators
 *
 * Based on the SourceTree/git-log graph drawing algorithm:
 * https://pvigier.github.io/2019/05/06/commit-graph-drawing-algorithms.html
 */

import {
  type SessionInfo,
  type SessionRole,
  getCompactionChain,
  normalizeSession,
} from './session-breadcrumbs-vm';

// =============================================================================
// Types
// =============================================================================

export interface GraphNode {
  sessionId: string;
  name: string;
  role?: SessionRole;
  status?: string;
  /** Lane (column) in the rail area */
  lane: number;
  /** Row index */
  row: number;
  /** Compaction segment IDs */
  segmentIds: string[];
  segmentCount: number;
  isMerge: boolean;
  mergeParentNames: string[];
  parentOriginIds: string[];
  isCurrent: boolean;
  createdAt?: string;
}

export interface GraphEdge {
  fromId: string;
  toId: string;
  fromLane: number;
  fromRow: number;
  toLane: number;
  toRow: number;
  type: 'parent' | 'merge';
}

/** A vertical line segment that passes through rows without a node */
export interface RailSegment {
  lane: number;
  fromRow: number;
  toRow: number;
}

export interface SessionGraphLayout {
  nodes: GraphNode[];
  edges: GraphEdge[];
  /** Vertical rail lines passing through intermediate rows */
  rails: RailSegment[];
  laneCount: number;
  rowCount: number;
}

// =============================================================================
// Layout Constants
// =============================================================================

/** Width of each lane in the rail area */
export const LANE_WIDTH = 16;
/** Height of each row */
export const ROW_HEIGHT = 28;
/** Padding around the graph */
export const GRAPH_PADDING = 12;
/** Radius of the node dot in the rail */
export const DOT_RADIUS = 4;
/** Left margin for the label area (after rail) */
export const LABEL_MARGIN = 8;

// =============================================================================
// Layout Algorithm
// =============================================================================

export function layoutSessionGraph(
  sessions: SessionInfo[],
  currentSessionId: string,
): SessionGraphLayout {
  if (sessions.length === 0) {
    return { nodes: [], edges: [], rails: [], laneCount: 0, rowCount: 0 };
  }

  const normalized = sessions.map(normalizeSession);
  const sessionMap = new Map(normalized.map(s => [s.id, s]));

  // Collapse compaction chains — one node per origin
  const origins = normalized.filter(s => !s.continuesFrom);
  const chainMap = new Map<string, SessionInfo[]>();
  const idToOrigin = new Map<string, string>();

  for (const origin of origins) {
    const chain = getCompactionChain(normalized, origin.id);
    chainMap.set(origin.id, chain);
    for (const seg of chain) {
      idToOrigin.set(seg.id, origin.id);
    }
  }

  // Build parent/child adjacency (origin-level)
  const parentsOf = new Map<string, string[]>();
  const childrenOf = new Map<string, string[]>();

  for (const origin of origins) {
    const chain = chainMap.get(origin.id) ?? [origin];
    const allParents = new Set<string>();
    for (const seg of chain) {
      for (const pid of seg.parentIds) {
        const po = idToOrigin.get(pid);
        if (po && po !== origin.id) allParents.add(po);
      }
    }
    parentsOf.set(origin.id, [...allParents]);
    for (const po of allParents) {
      const ch = childrenOf.get(po) ?? [];
      if (!ch.includes(origin.id)) ch.push(origin.id);
      childrenOf.set(po, ch);
    }
  }

  // Topological sort by creation time
  const sorted = [...origins].sort((a, b) => {
    const at = a.createdAt ?? '';
    const bt = b.createdAt ?? '';
    return at.localeCompare(bt);
  });

  // Lane assignment — git-log style with "active lanes" list
  const laneOf = new Map<string, number>();
  const activeLanes: (string | null)[] = []; // Which origin occupies each lane

  for (const origin of sorted) {
    const parents = parentsOf.get(origin.id) ?? [];

    if (parents.length === 0) {
      // Root — claim a new lane
      const lane = activeLanes.length;
      activeLanes.push(origin.id);
      laneOf.set(origin.id, lane);
    } else {
      // Find parent's lane
      const primaryParent = parents[0]!;
      const parentLane = laneOf.get(primaryParent) ?? 0;
      const siblings = childrenOf.get(primaryParent) ?? [];
      const sibIdx = siblings.indexOf(origin.id);

      if (sibIdx === 0) {
        // First child inherits parent's lane
        activeLanes[parentLane] = origin.id;
        laneOf.set(origin.id, parentLane);
      } else {
        // Subsequent children get new lanes — find first free or append
        let lane = activeLanes.indexOf(null);
        if (lane === -1) {
          lane = activeLanes.length;
          activeLanes.push(null);
        }
        activeLanes[lane] = origin.id;
        laneOf.set(origin.id, lane);
      }
    }
  }

  const maxLane = activeLanes.length;

  // Row assignment
  const rowOf = new Map<string, number>();
  sorted.forEach((o, i) => rowOf.set(o.id, i));

  // Build nodes
  const currentOrigin = idToOrigin.get(currentSessionId) ?? currentSessionId;

  const nodes: GraphNode[] = sorted.map(origin => {
    const chain = chainMap.get(origin.id) ?? [origin];
    const latest = chain.length > 0 ? chain[chain.length - 1]! : origin;
    const parents = parentsOf.get(origin.id) ?? [];
    const mergeParentNames =
      parents.length > 1 ? parents.map(pid => sessionMap.get(pid)?.name ?? pid) : [];
    const isCurrent = chain.some(s => s.id === currentSessionId) || origin.id === currentOrigin;

    return {
      sessionId: origin.id,
      name: origin.name,
      ...(origin.role ? { role: origin.role } : {}),
      ...(latest.status ? { status: latest.status } : {}),
      lane: laneOf.get(origin.id) ?? 0,
      row: rowOf.get(origin.id) ?? 0,
      segmentIds: chain.map(s => s.id),
      segmentCount: chain.length,
      isMerge: parents.length > 1,
      mergeParentNames,
      parentOriginIds: parents,
      isCurrent,
      ...(origin.createdAt ? { createdAt: origin.createdAt } : {}),
    };
  });

  // Build edges
  const edges: GraphEdge[] = [];
  for (const node of nodes) {
    for (let i = 0; i < node.parentOriginIds.length; i++) {
      const pid = node.parentOriginIds[i]!;
      edges.push({
        fromId: pid,
        toId: node.sessionId,
        fromLane: laneOf.get(pid) ?? 0,
        fromRow: rowOf.get(pid) ?? 0,
        toLane: node.lane,
        toRow: node.row,
        type: i === 0 ? 'parent' : 'merge',
      });
    }
  }

  // Build rail segments — vertical lines in each lane between connected nodes
  const rails: RailSegment[] = [];
  for (const edge of edges) {
    if (edge.fromLane === edge.toLane && edge.toRow - edge.fromRow > 1) {
      rails.push({
        lane: edge.fromLane,
        fromRow: edge.fromRow,
        toRow: edge.toRow,
      });
    }
  }

  return {
    nodes,
    edges,
    rails,
    laneCount: maxLane,
    rowCount: sorted.length,
  };
}

// =============================================================================
// SVG Helpers
// =============================================================================

/** X position of a lane center in the rail */
export function laneX(lane: number): number {
  return GRAPH_PADDING + lane * LANE_WIDTH + LANE_WIDTH / 2;
}

/** Y position of a row center */
export function rowY(row: number): number {
  return GRAPH_PADDING + row * ROW_HEIGHT + ROW_HEIGHT / 2;
}

/** X position where labels start (after all lanes) */
export function labelX(laneCount: number): number {
  return GRAPH_PADDING + laneCount * LANE_WIDTH + LABEL_MARGIN;
}

/** SVG path for an edge */
export function edgePath(edge: GraphEdge): string {
  const x1 = laneX(edge.fromLane);
  const y1 = rowY(edge.fromRow);
  const x2 = laneX(edge.toLane);
  const y2 = rowY(edge.toRow);

  if (x1 === x2) {
    // Straight vertical
    return `M ${x1} ${y1 + DOT_RADIUS} L ${x2} ${y2 - DOT_RADIUS}`;
  }

  // Diagonal: go down from source, then over to target lane, then down to target
  // This avoids overlapping with labels by staying in the rail area
  const midY = y1 + ROW_HEIGHT * 0.6;
  return `M ${x1} ${y1 + DOT_RADIUS} L ${x1} ${midY} L ${x2} ${y2 - DOT_RADIUS}`;
}

/** Total dimensions */
export function graphDimensions(
  layout: SessionGraphLayout,
  labelWidth: number,
): {
  width: number;
  height: number;
} {
  return {
    width: GRAPH_PADDING * 2 + layout.laneCount * LANE_WIDTH + LABEL_MARGIN + labelWidth,
    height: GRAPH_PADDING * 2 + layout.rowCount * ROW_HEIGHT,
  };
}
