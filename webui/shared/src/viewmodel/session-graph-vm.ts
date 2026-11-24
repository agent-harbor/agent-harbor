/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Graph Layout ViewModel — flat iteration-aware layout
 *
 * The long-horizon execution loop has a predictable structure:
 *   Manager → Implementation → {fork: Coordinator + Reviewers} → Supervisor → next iteration
 *
 * This layout renders it as a flat vertical list with explicit
 * fork/merge markers. No deep nesting — fork children are all at
 * one indent level, then merge back to the spine.
 */

import {
  type SessionInfo,
  type SessionRole,
  getCompactionChain,
  normalizeSession,
} from './session-breadcrumbs-vm.js';

// =============================================================================
// Types
// =============================================================================

export type RowKind = 'node' | 'fork-start' | 'fork-end';

export interface GraphRow {
  kind: RowKind;
  /** For 'node' rows: the session data */
  sessionId?: string;
  name?: string;
  role?: SessionRole;
  status?: string;
  segmentIds?: string[];
  segmentCount?: number;
  isMerge?: boolean;
  mergeParentNames?: string[];
  isCurrent?: boolean;
  createdAt?: string;
  /** Whether this node is inside a fork group (indented) */
  isForked?: boolean;
  /** For fork-start/fork-end: how many children in the fork */
  forkCount?: number;
}

export interface SessionGraphLayout {
  rows: GraphRow[];
}

// =============================================================================
// Layout Constants
// =============================================================================

export const ROW_HEIGHT = 28;
export const GRAPH_PADDING = 8;

// =============================================================================
// Layout Algorithm
// =============================================================================

export function layoutSessionGraph(
  sessions: SessionInfo[],
  currentSessionId: string,
): SessionGraphLayout {
  if (sessions.length === 0) {
    return { rows: [] };
  }

  const normalized = sessions.map(normalizeSession);
  const sessionMap = new Map(normalized.map(s => [s.id, s]));

  // Collapse compaction chains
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

  // Build parent→children adjacency (origin-level)
  const childrenOf = new Map<string, string[]>();
  const parentsOf = new Map<string, string[]>();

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

  // Sort children by creation time
  for (const [, children] of childrenOf) {
    children.sort((a, b) => {
      const sa = sessionMap.get(a);
      const sb = sessionMap.get(b);
      return (sa?.createdAt ?? '').localeCompare(sb?.createdAt ?? '');
    });
  }

  // Find roots
  const roots = origins
    .filter(o => (parentsOf.get(o.id) ?? []).length === 0)
    .sort((a, b) => (a.createdAt ?? '').localeCompare(b.createdAt ?? ''));

  // Build rows by walking the graph
  const currentOrigin = idToOrigin.get(currentSessionId) ?? currentSessionId;
  const rows: GraphRow[] = [];
  const visited = new Set<string>();

  function makeNodeRow(originId: string, isForked: boolean): GraphRow {
    const origin = sessionMap.get(originId)!;
    const chain = chainMap.get(originId) ?? [origin];
    const latest = chain.length > 0 ? chain[chain.length - 1]! : origin;
    const parents = parentsOf.get(originId) ?? [];
    const mergeParentNames =
      parents.length > 1 ? parents.map(pid => sessionMap.get(pid)?.name ?? pid) : [];
    const isCurrent = chain.some(s => s.id === currentSessionId) || originId === currentOrigin;

    return {
      kind: 'node',
      sessionId: originId,
      name: origin.name,
      ...(origin.role ? { role: origin.role } : {}),
      ...(latest.status ? { status: latest.status } : {}),
      segmentIds: chain.map(s => s.id),
      segmentCount: chain.length,
      isMerge: parents.length > 1,
      mergeParentNames,
      isCurrent,
      ...(origin.createdAt ? { createdAt: origin.createdAt } : {}),
      isForked,
    };
  }

  function visit(originId: string) {
    if (visited.has(originId)) return;
    if (!sessionMap.has(originId)) return;
    visited.add(originId);

    const children = childrenOf.get(originId) ?? [];

    // Emit this node on the spine
    rows.push(makeNodeRow(originId, false));

    if (children.length === 0) return;

    if (children.length === 1) {
      // Single child — continue on the spine (no fork)
      visit(children[0]!);
    } else {
      // Multiple children — this is a fork point.
      // Direct children are fork members UNLESS they are merge nodes
      // (i.e., they also have parents from other siblings in this fork).
      // Merge nodes go on the spine AFTER the fork-end marker.
      const childSet = new Set(children);
      const forkMembers: string[] = [];
      const mergeMembers: string[] = [];

      for (const childId of children) {
        const parents = parentsOf.get(childId) ?? [];
        // A child is a merge node if it has parents that are also
        // children of the same fork parent (sibling dependencies)
        const hasSiblingParent = parents.some(pid => childSet.has(pid) && pid !== childId);
        if (hasSiblingParent || parents.length > 1) {
          mergeMembers.push(childId);
        } else {
          forkMembers.push(childId);
        }
      }

      // Also find non-direct-child merge nodes (grandchildren that
      // merge outputs from fork members)
      for (const origin of origins) {
        if (visited.has(origin.id) || childSet.has(origin.id)) continue;
        const parents = parentsOf.get(origin.id) ?? [];
        const parentsInFork = parents.filter(pid => childSet.has(pid) || pid === originId);
        if (parentsInFork.length > 1) {
          mergeMembers.push(origin.id);
        }
      }

      // Emit fork group with non-merge children
      if (forkMembers.length > 0) {
        rows.push({ kind: 'fork-start', forkCount: forkMembers.length });

        for (const childId of forkMembers) {
          if (!visited.has(childId)) {
            visited.add(childId);
            rows.push(makeNodeRow(childId, true));
          }
        }

        rows.push({ kind: 'fork-end', forkCount: forkMembers.length });
      }

      // Continue spine with merge nodes
      for (const mergeId of mergeMembers) {
        visit(mergeId);
      }
    }
  }

  for (const root of roots) {
    visit(root.id);
  }

  // Emit any unvisited nodes (merge nodes reached from multiple parents)
  for (const origin of origins) {
    if (!visited.has(origin.id)) {
      visited.add(origin.id);
      rows.push(makeNodeRow(origin.id, false));
    }
  }

  return { rows };
}
