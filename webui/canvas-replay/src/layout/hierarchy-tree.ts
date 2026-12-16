/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `hierarchy_tree` deterministic spatial layout (§5.3, `ICSR-AREQ6`):
 *   - Builds a cycle-safe forest from `parent_session_id` (Manager → Coordinator
 *     → Implementer / Reviewer / Supervisor)
 *   - Computes bottom-up subtree bounding boxes (Reingold-Tilford adapted for
 *     variable-size pane rectangles, with balanced grid wrapping for wide
 *     pure-leaf fan-outs) guaranteeing zero pairwise overlaps
 *   - Wires smooth cubic Bézier spawn edges from parent bottom-center to child
 *     top-center.
 */

import type { ReplayManifest, SessionEntry } from '../codec/manifest';
import { computePaneWorldSize } from '../engine/camera';
import {
  buildSpawnEdge,
  computeUnionBounds,
  type LayoutOptions,
  type LayoutPositionedPane,
  type SpawnEdge,
  type SpatialLayoutResult,
} from './types';

const DEFAULT_SIBLING_GAP = 48;
const DEFAULT_LEVEL_GAP = 140;
const DEFAULT_FOREST_GAP = 180;
const DEFAULT_LEAF_WRAP_THRESHOLD = 10;

interface TreeNode {
  session: SessionEntry;
  parent: TreeNode | null;
  children: TreeNode[];
  width: number;
  height: number;
  depth: number;
  /** Computed bottom-up subtree bounding box dimensions. */
  subtreeWidth: number;
  subtreeHeight: number;
  /** Whether direct children are wrapped as a compact leaf grid. */
  wrappedLeafGrid: boolean;
  /** Cached column/row metrics when `wrappedLeafGrid === true`. */
  leafGridCols: number;
  leafColWidths: number[];
  leafRowHeights: number[];
  leafGridWidth: number;
  leafGridHeight: number;
  /** Single-row children total width when `wrappedLeafGrid === false`. */
  childrenRowWidth: number;
}

function sortSessionsDeterministically(a: SessionEntry, b: SessionEntry): number {
  return a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id);
}

/**
 * Build a cycle-safe forest of `TreeNode`s ordered by `(started_at_ms, session_id)`.
 */
function buildSessionForest(sessions: readonly SessionEntry[]): TreeNode[] {
  const sorted = sessions.slice().sort(sortSessionsDeterministically);
  const nodeById = new Map<string, TreeNode>();

  for (const session of sorted) {
    const sz = computePaneWorldSize(session.initial_cols, session.initial_rows);
    nodeById.set(session.session_id, {
      session,
      parent: null,
      children: [],
      width: sz.width,
      height: sz.height,
      depth: 0,
      subtreeWidth: sz.width,
      subtreeHeight: sz.height,
      wrappedLeafGrid: false,
      leafGridCols: 0,
      leafColWidths: [],
      leafRowHeights: [],
      leafGridWidth: 0,
      leafGridHeight: 0,
      childrenRowWidth: 0,
    });
  }

  // Wire parent links while preventing self-loops and cycles.
  const createsCycle = (child: TreeNode, candidateParent: TreeNode): boolean => {
    let cursor: TreeNode | null = candidateParent;
    while (cursor !== null) {
      if (cursor === child) return true;
      cursor = cursor.parent;
    }
    return false;
  };

  const roots: TreeNode[] = [];
  for (const session of sorted) {
    const node = nodeById.get(session.session_id)!;
    const parentId = session.parent_session_id;
    const candidateParent =
      parentId && parentId !== session.session_id ? (nodeById.get(parentId) ?? null) : null;

    if (candidateParent && !createsCycle(node, candidateParent)) {
      node.parent = candidateParent;
      candidateParent.children.push(node);
    } else {
      roots.push(node);
    }
  }

  // Sort children deterministically at every level and compute depths iteratively.
  const stack: TreeNode[] = [];
  for (const r of roots) {
    r.depth = 0;
    stack.push(r);
  }
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (cur.children.length > 1) {
      cur.children.sort((a, b) => sortSessionsDeterministically(a.session, b.session));
    }
    for (const child of cur.children) {
      child.depth = cur.depth + 1;
      stack.push(child);
    }
  }

  return roots;
}

/**
 * Bottom-up subtree measurement (iterative post-order so deep trees never blow the call stack).
 */
function measureSubtrees(
  roots: readonly TreeNode[],
  siblingGap: number,
  levelGap: number,
  leafWrapThreshold: number,
): void {
  const postOrder: TreeNode[] = [];
  const visitStack: TreeNode[] = roots.slice().reverse();
  while (visitStack.length > 0) {
    const node = visitStack.pop()!;
    postOrder.push(node);
    for (let i = 0; i < node.children.length; i++) {
      visitStack.push(node.children[i]!);
    }
  }

  const leafRowGap = Math.max(siblingGap, Math.round(levelGap * 0.65));

  for (let i = postOrder.length - 1; i >= 0; i--) {
    const node = postOrder[i]!;
    if (node.children.length === 0) {
      node.subtreeWidth = node.width;
      node.subtreeHeight = node.height;
      node.wrappedLeafGrid = false;
      continue;
    }

    const allChildrenAreLeaves = node.children.every(c => c.children.length === 0);
    if (allChildrenAreLeaves && node.children.length > leafWrapThreshold) {
      // Pack pure-leaf fan-out into a balanced non-overlapping grid under this parent.
      const cols = Math.max(2, Math.ceil(Math.sqrt(node.children.length * 1.5)));
      const rows = Math.ceil(node.children.length / cols);
      const colWidths = new Array<number>(cols).fill(0);
      const rowHeights = new Array<number>(rows).fill(0);

      for (let idx = 0; idx < node.children.length; idx++) {
        const c = node.children[idx]!;
        const col = idx % cols;
        const row = Math.floor(idx / cols);
        if (c.width > colWidths[col]!) colWidths[col] = c.width;
        if (c.height > rowHeights[row]!) rowHeights[row] = c.height;
      }

      let gridW = 0;
      for (let col = 0; col < cols; col++) {
        gridW += colWidths[col]!;
        if (col + 1 < cols) gridW += siblingGap;
      }
      let gridH = 0;
      for (let row = 0; row < rows; row++) {
        gridH += rowHeights[row]!;
        if (row + 1 < rows) gridH += leafRowGap;
      }

      node.wrappedLeafGrid = true;
      node.leafGridCols = cols;
      node.leafColWidths = colWidths;
      node.leafRowHeights = rowHeights;
      node.leafGridWidth = gridW;
      node.leafGridHeight = gridH;
      node.subtreeWidth = Math.max(node.width, gridW);
      node.subtreeHeight = node.height + levelGap + gridH;
    } else {
      // Classic Reingold-Tilford single-row subtree packing for variable-width subtrees.
      let totalChildW = 0;
      let maxChildH = 0;
      for (let idx = 0; idx < node.children.length; idx++) {
        const c = node.children[idx]!;
        totalChildW += c.subtreeWidth;
        if (idx + 1 < node.children.length) totalChildW += siblingGap;
        if (c.subtreeHeight > maxChildH) maxChildH = c.subtreeHeight;
      }

      node.wrappedLeafGrid = false;
      node.childrenRowWidth = totalChildW;
      node.subtreeWidth = Math.max(node.width, totalChildW);
      node.subtreeHeight = node.height + levelGap + maxChildH;
    }
  }
}

/**
 * Top-down placement of a subtree rooted at `root` strictly inside
 * `[originX, originX + root.subtreeWidth] × [originY, originY + root.subtreeHeight]`.
 */
function placeSubtree(
  root: TreeNode,
  originX: number,
  originY: number,
  siblingGap: number,
  levelGap: number,
  outPanes: Map<string, LayoutPositionedPane>,
): void {
  const leafRowGap = Math.max(siblingGap, Math.round(levelGap * 0.65));
  const queue: Array<{ node: TreeNode; x: number; y: number }> = [
    { node: root, x: originX, y: originY },
  ];

  for (let head = 0; head < queue.length; head++) {
    const { node, x, y } = queue[head]!;
    const paneX = x + (node.subtreeWidth - node.width) / 2;
    const paneY = y;

    outPanes.set(node.session.session_id, {
      sessionId: node.session.session_id,
      x: paneX,
      y: paneY,
      width: node.width,
      height: node.height,
      depth: node.depth,
    });

    if (node.children.length === 0) continue;

    const childStartY = paneY + node.height + levelGap;

    if (node.wrappedLeafGrid) {
      const gridOriginX = x + (node.subtreeWidth - node.leafGridWidth) / 2;
      const colOffsets: number[] = [];
      let cx = gridOriginX;
      for (let c = 0; c < node.leafGridCols; c++) {
        colOffsets.push(cx);
        cx += node.leafColWidths[c]! + siblingGap;
      }

      const rowOffsets: number[] = [];
      let ry = childStartY;
      for (let r = 0; r < node.leafRowHeights.length; r++) {
        rowOffsets.push(ry);
        ry += node.leafRowHeights[r]! + leafRowGap;
      }

      for (let idx = 0; idx < node.children.length; idx++) {
        const child = node.children[idx]!;
        const col = idx % node.leafGridCols;
        const row = Math.floor(idx / node.leafGridCols);
        const cellX = colOffsets[col]! + (node.leafColWidths[col]! - child.width) / 2;
        const cellY = rowOffsets[row]!;
        outPanes.set(child.session.session_id, {
          sessionId: child.session.session_id,
          x: cellX,
          y: cellY,
          width: child.width,
          height: child.height,
          depth: child.depth,
        });
      }
    } else {
      let childX = x + (node.subtreeWidth - node.childrenRowWidth) / 2;
      for (const child of node.children) {
        queue.push({ node: child, x: childX, y: childStartY });
        childX += child.subtreeWidth + siblingGap;
      }
    }
  }
}

/**
 * Compute the deterministic non-overlapping `hierarchy_tree` spatial layout with
 * smooth cubic Bézier spawn edges connecting every parent to its children.
 */
export function computeHierarchyTreeLayout(
  manifest: ReplayManifest,
  options: LayoutOptions = {},
): SpatialLayoutResult {
  const siblingGap = Math.max(12, options.treeSiblingGap ?? options.gutter ?? DEFAULT_SIBLING_GAP);
  const levelGap = Math.max(48, options.treeLevelGap ?? DEFAULT_LEVEL_GAP);
  const forestGap = Math.max(60, options.treeForestGap ?? DEFAULT_FOREST_GAP);
  const leafWrapThreshold = Math.max(
    2,
    options.treeLeafWrapThreshold ?? DEFAULT_LEAF_WRAP_THRESHOLD,
  );

  const panes = new Map<string, LayoutPositionedPane>();
  const edges: SpawnEdge[] = [];

  if (manifest.sessions.length === 0) {
    return {
      mode: 'hierarchy_tree',
      panes,
      bounds: { x: 0, y: 0, width: 0, height: 0 },
      clusters: [],
      edges,
      timeRings: [],
    };
  }

  const roots = buildSessionForest(manifest.sessions);
  measureSubtrees(roots, siblingGap, levelGap, leafWrapThreshold);

  // Arrange forest roots on a single row when <= 6 roots, or a balanced grid for many independent roots.
  if (roots.length <= 6) {
    let cursorX = 0;
    for (const root of roots) {
      placeSubtree(root, cursorX, 0, siblingGap, levelGap, panes);
      cursorX += root.subtreeWidth + forestGap;
    }
  } else {
    const gridCols = Math.ceil(Math.sqrt(roots.length * 1.4));
    const gridRows = Math.ceil(roots.length / gridCols);
    const colWidths = new Array<number>(gridCols).fill(0);
    const rowHeights = new Array<number>(gridRows).fill(0);

    for (let i = 0; i < roots.length; i++) {
      const root = roots[i]!;
      const col = i % gridCols;
      const row = Math.floor(i / gridCols);
      if (root.subtreeWidth > colWidths[col]!) colWidths[col] = root.subtreeWidth;
      if (root.subtreeHeight > rowHeights[row]!) rowHeights[row] = root.subtreeHeight;
    }

    const colOffsets: number[] = [];
    let ox = 0;
    for (let c = 0; c < gridCols; c++) {
      colOffsets.push(ox);
      ox += colWidths[c]! + forestGap;
    }
    const rowOffsets: number[] = [];
    let oy = 0;
    for (let r = 0; r < gridRows; r++) {
      rowOffsets.push(oy);
      oy += rowHeights[r]! + forestGap;
    }

    for (let i = 0; i < roots.length; i++) {
      const root = roots[i]!;
      const col = i % gridCols;
      const row = Math.floor(i / gridCols);
      placeSubtree(root, colOffsets[col]!, rowOffsets[row]!, siblingGap, levelGap, panes);
    }
  }

  // Emit smooth cubic Bézier spawn edges in deterministic child start order.
  const queue: TreeNode[] = roots.slice();
  for (let head = 0; head < queue.length; head++) {
    const parentNode = queue[head]!;
    const parentPane = panes.get(parentNode.session.session_id);
    if (!parentPane) continue;

    for (const childNode of parentNode.children) {
      const childPane = panes.get(childNode.session.session_id);
      if (childPane) {
        const edge = buildSpawnEdge(parentPane, childPane, childNode.session.started_at_ms);
        childPane.parentEdgeId = edge.id;
        edges.push(edge);
      }
      queue.push(childNode);
    }
  }

  return {
    mode: 'hierarchy_tree',
    panes,
    bounds: computeUnionBounds(panes.values()),
    clusters: [],
    edges,
    timeRings: [],
  };
}
