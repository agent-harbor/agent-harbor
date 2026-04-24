/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Graph Layout ViewModel — directory-tree style
 *
 * Renders sessions as a tree listing (like `tree` command or directory
 * listings). Siblings are listed vertically under their parent, using
 * ├──, └──, │ connectors. No cascading lanes — just one column of
 * indentation per depth level.
 *
 * Forking is typically one level deep (e.g., multiple review agents
 * spawned from an implementation session), so this flat sibling layout
 * is the natural representation.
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

export interface TreeNode {
  sessionId: string;
  name: string;
  role?: SessionRole;
  status?: string;
  /** Depth in the tree (0 = root) */
  depth: number;
  /** Compaction segment IDs */
  segmentIds: string[];
  segmentCount: number;
  isMerge: boolean;
  mergeParentNames: string[];
  isCurrent: boolean;
  createdAt?: string;
  /** Tree connector type for this node */
  connector: 'root' | 'child' | 'last-child';
  /** Whether the ancestor at each depth has more siblings below */
  ancestorHasMore: boolean[];
}

export interface SessionTreeLayout {
  nodes: TreeNode[];
}

// =============================================================================
// Layout Constants
// =============================================================================

/** Width of each indent level */
export const INDENT_WIDTH = 20;
/** Height of each row */
export const ROW_HEIGHT = 24;
/** Left padding */
export const TREE_PADDING = 12;

// =============================================================================
// Layout Algorithm
// =============================================================================

export function layoutSessionTree(
  sessions: SessionInfo[],
  currentSessionId: string,
): SessionTreeLayout {
  if (sessions.length === 0) {
    return { nodes: [] };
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

  // Find roots (no parents)
  const roots = origins.filter(o => {
    const parents = parentsOf.get(o.id) ?? [];
    return parents.length === 0;
  });

  // Sort children by creation time
  for (const [, children] of childrenOf) {
    children.sort((a, b) => {
      const sa = sessionMap.get(a);
      const sb = sessionMap.get(b);
      return (sa?.createdAt ?? '').localeCompare(sb?.createdAt ?? '');
    });
  }

  // DFS to build tree node list
  const currentOrigin = idToOrigin.get(currentSessionId) ?? currentSessionId;
  const result: TreeNode[] = [];
  const visited = new Set<string>();

  function visit(
    originId: string,
    depth: number,
    connector: 'root' | 'child' | 'last-child',
    ancestorHasMore: boolean[],
  ) {
    if (visited.has(originId)) return;
    visited.add(originId);

    const origin = sessionMap.get(originId);
    if (!origin) return;

    const chain = chainMap.get(originId) ?? [origin];
    const latest = chain.length > 0 ? chain[chain.length - 1]! : origin;
    const parents = parentsOf.get(originId) ?? [];
    const mergeParentNames =
      parents.length > 1 ? parents.map(pid => sessionMap.get(pid)?.name ?? pid) : [];
    const isCurrent = chain.some(s => s.id === currentSessionId) || originId === currentOrigin;

    result.push({
      sessionId: originId,
      name: origin.name,
      ...(origin.role ? { role: origin.role } : {}),
      ...(latest.status ? { status: latest.status } : {}),
      depth,
      segmentIds: chain.map(s => s.id),
      segmentCount: chain.length,
      isMerge: parents.length > 1,
      mergeParentNames,
      isCurrent,
      ...(origin.createdAt ? { createdAt: origin.createdAt } : {}),
      connector,
      ancestorHasMore: [...ancestorHasMore],
    });

    // Visit children
    const children = childrenOf.get(originId) ?? [];
    children.forEach((childId, idx) => {
      const isLast = idx === children.length - 1;
      visit(childId, depth + 1, isLast ? 'last-child' : 'child', [...ancestorHasMore, !isLast]);
    });
  }

  // Sort roots by creation time
  roots.sort((a, b) => (a.createdAt ?? '').localeCompare(b.createdAt ?? ''));

  roots.forEach(root => {
    visit(root.id, 0, 'root', []);
  });

  // Visit any unvisited nodes (merge nodes that weren't reached via tree traversal)
  for (const origin of origins) {
    if (!visited.has(origin.id)) {
      visit(origin.id, 0, 'root', []);
    }
  }

  return { nodes: result };
}
