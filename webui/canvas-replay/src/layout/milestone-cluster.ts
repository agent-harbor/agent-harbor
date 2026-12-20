/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `milestone_cluster` deterministic spatial layout (§5.3, `ICSR-AREQ6`):
 *   - Partitions sessions by `milestone`
 *   - Packs each milestone's panes via deterministic shelf bin-packing sorted by
 *     `(started_at_ms, session_id)`
 *   - Wraps each cluster in a translucent rounded cluster halo with floating
 *     milestone header & completion progress bar area
 *   - Arranges cluster boxes on a balanced meta-grid with `180`-unit inter-cluster
 *     margins (guaranteed zero intra-cluster and inter-cluster overlap).
 */

import type { MilestoneEntry, ReplayManifest, SessionEntry } from '../codec/manifest';
import { computePaneWorldSize } from '../engine/camera';
import {
  computeUnionBounds,
  pickClusterColor,
  type ClusterHalo,
  type LayoutOptions,
  type LayoutPositionedPane,
  type SpatialLayoutResult,
} from './types';

const DEFAULT_GUTTER = 40;
const DEFAULT_CLUSTER_PADDING = 48;
const DEFAULT_CLUSTER_HEADER_HEIGHT = 72;
const DEFAULT_CLUSTER_MARGIN = 180;

interface LocalPlacedPane {
  session: SessionEntry;
  x: number;
  y: number;
  width: number;
  height: number;
}

interface PackedCluster {
  id: string;
  label: string;
  subtitle: string;
  color: string;
  startMs?: number;
  endMs?: number;
  localPanes: LocalPlacedPane[];
  contentWidth: number;
  contentHeight: number;
  boxWidth: number;
  boxHeight: number;
  headerHeight: number;
}

/**
 * Deterministic shelf packer for variable-size panes sorted by
 * `(started_at_ms, session_id)`. Shelves are strictly disjoint in Y and panes
 * on each shelf are strictly disjoint in X, guaranteeing zero overlap.
 */
function packClusterShelves(
  sessions: readonly SessionEntry[],
  gutter: number,
  aspectRatio = 1.55,
): { panes: LocalPlacedPane[]; width: number; height: number } {
  if (sessions.length === 0) {
    return { panes: [], width: 0, height: 0 };
  }

  const sizes = sessions.map(s => computePaneWorldSize(s.initial_cols, s.initial_rows));
  let totalArea = 0;
  let maxPaneWidth = 0;
  for (const sz of sizes) {
    totalArea += (sz.width + gutter) * (sz.height + gutter);
    if (sz.width > maxPaneWidth) maxPaneWidth = sz.width;
  }

  const targetWidth = Math.max(maxPaneWidth, Math.ceil(Math.sqrt(totalArea * aspectRatio)));

  const placed: LocalPlacedPane[] = [];
  let shelfY = 0;
  let shelfHeight = 0;
  let cursorX = 0;
  let maxWidth = 0;

  for (let i = 0; i < sessions.length; i++) {
    const session = sessions[i]!;
    const sz = sizes[i]!;

    // Start a new shelf when the pane would exceed targetWidth (unless shelf is empty).
    if (cursorX > 0 && cursorX + sz.width > targetWidth) {
      shelfY += shelfHeight + gutter;
      shelfHeight = 0;
      cursorX = 0;
    }

    placed.push({
      session,
      x: cursorX,
      y: shelfY,
      width: sz.width,
      height: sz.height,
    });

    cursorX += sz.width + gutter;
    if (cursorX - gutter > maxWidth) {
      maxWidth = cursorX - gutter;
    }
    if (sz.height > shelfHeight) {
      shelfHeight = sz.height;
    }
  }

  return {
    panes: placed,
    width: maxWidth,
    height: shelfY + shelfHeight,
  };
}

/**
 * Compute the deterministic non-overlapping `milestone_cluster` spatial layout.
 */
export function computeMilestoneClusterLayout(
  manifest: ReplayManifest,
  options: LayoutOptions = {},
): SpatialLayoutResult {
  const gutter = Math.max(8, options.gutter ?? DEFAULT_GUTTER);
  const clusterPadding = Math.max(16, options.clusterPadding ?? DEFAULT_CLUSTER_PADDING);
  const clusterMargin = Math.max(40, options.clusterMargin ?? DEFAULT_CLUSTER_MARGIN);
  const headerHeight = DEFAULT_CLUSTER_HEADER_HEIGHT;

  const panes = new Map<string, LayoutPositionedPane>();
  const clusters: ClusterHalo[] = [];

  if (manifest.sessions.length === 0) {
    return {
      mode: 'milestone_cluster',
      panes,
      bounds: { x: 0, y: 0, width: 0, height: 0 },
      clusters,
      edges: [],
      timeRings: [],
    };
  }

  // Group sessions by milestone ID.
  const grouped = new Map<string, SessionEntry[]>();
  for (const session of manifest.sessions) {
    const key = session.milestone || 'unassigned';
    let list = grouped.get(key);
    if (!list) {
      list = [];
      grouped.set(key, list);
    }
    list.push(session);
  }

  // Preserve manifest milestone ordering first, then any extra IDs sorted lexicographically.
  const milestoneMeta = new Map<string, MilestoneEntry>();
  const orderedIds: string[] = [];
  const seenIds = new Set<string>();
  for (const m of manifest.milestones) {
    milestoneMeta.set(m.id, m);
    if (grouped.has(m.id) && !seenIds.has(m.id)) {
      orderedIds.push(m.id);
      seenIds.add(m.id);
    }
  }
  const extraIds = Array.from(grouped.keys())
    .filter(id => !seenIds.has(id))
    .sort((a, b) => a.localeCompare(b));
  orderedIds.push(...extraIds);

  // Pack panes inside each milestone cluster.
  const packedClusters: PackedCluster[] = [];
  for (let idx = 0; idx < orderedIds.length; idx++) {
    const id = orderedIds[idx]!;
    const sessions = grouped
      .get(id)!
      .slice()
      .sort(
        (a, b) => a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id),
      );
    const meta = milestoneMeta.get(id);
    const packed = packClusterShelves(sessions, gutter);

    const boxWidth = packed.width + clusterPadding * 2;
    const boxHeight = headerHeight + packed.height + clusterPadding * 2;

    let minStart = Number.POSITIVE_INFINITY;
    let maxEnd = Number.NEGATIVE_INFINITY;
    for (const s of sessions) {
      if (s.started_at_ms < minStart) minStart = s.started_at_ms;
      if (s.ended_at_ms > maxEnd) maxEnd = s.ended_at_ms;
    }

    const startMs = meta?.start_ms ?? (Number.isFinite(minStart) ? minStart : undefined);
    const endMs = meta?.end_ms ?? (Number.isFinite(maxEnd) ? maxEnd : undefined);

    packedClusters.push({
      id,
      label: meta ? `${meta.id} · ${meta.title}` : id,
      subtitle: `${sessions.length} session${sessions.length === 1 ? '' : 's'}`,
      color: meta?.color || pickClusterColor(idx),
      ...(startMs !== undefined ? { startMs } : {}),
      ...(endMs !== undefined ? { endMs } : {}),
      localPanes: packed.panes,
      contentWidth: packed.width,
      contentHeight: packed.height,
      boxWidth,
      boxHeight,
      headerHeight,
    });
  }

  // Place milestone cluster boxes on a balanced meta-grid with `clusterMargin` spacing.
  const metaCols = Math.max(1, Math.ceil(Math.sqrt(packedClusters.length * 1.35)));
  const metaRows = Math.ceil(packedClusters.length / metaCols);
  const colWidths = new Array<number>(metaCols).fill(0);
  const rowHeights = new Array<number>(metaRows).fill(0);

  for (let i = 0; i < packedClusters.length; i++) {
    const c = packedClusters[i]!;
    const col = i % metaCols;
    const row = Math.floor(i / metaCols);
    if (c.boxWidth > colWidths[col]!) colWidths[col] = c.boxWidth;
    if (c.boxHeight > rowHeights[row]!) rowHeights[row] = c.boxHeight;
  }

  const colOffsets: number[] = [];
  let ox = 0;
  for (let col = 0; col < metaCols; col++) {
    colOffsets.push(ox);
    ox += colWidths[col]! + clusterMargin;
  }

  const rowOffsets: number[] = [];
  let oy = 0;
  for (let row = 0; row < metaRows; row++) {
    rowOffsets.push(oy);
    oy += rowHeights[row]! + clusterMargin;
  }

  for (let i = 0; i < packedClusters.length; i++) {
    const c = packedClusters[i]!;
    const col = i % metaCols;
    const row = Math.floor(i / metaCols);
    const boxX = colOffsets[col]!;
    const boxY = rowOffsets[row]!;

    const paneOriginX = boxX + clusterPadding;
    const paneOriginY = boxY + clusterPadding + c.headerHeight;
    const sessionIds: string[] = [];

    for (const lp of c.localPanes) {
      sessionIds.push(lp.session.session_id);
      panes.set(lp.session.session_id, {
        sessionId: lp.session.session_id,
        x: paneOriginX + lp.x,
        y: paneOriginY + lp.y,
        width: lp.width,
        height: lp.height,
        clusterId: c.id,
      });
    }

    clusters.push({
      id: c.id,
      kind: 'milestone',
      label: c.label,
      subtitle: c.subtitle,
      color: c.color,
      rect: {
        x: boxX,
        y: boxY,
        width: c.boxWidth,
        height: c.boxHeight,
      },
      headerHeight: c.headerHeight,
      sessionIds,
      ...(c.startMs !== undefined ? { startMs: c.startMs } : {}),
      ...(c.endMs !== undefined ? { endMs: c.endMs } : {}),
    });
  }

  return {
    mode: 'milestone_cluster',
    panes,
    bounds: computeUnionBounds(panes.values(), clusters),
    clusters,
    edges: [],
    timeRings: [],
  };
}
