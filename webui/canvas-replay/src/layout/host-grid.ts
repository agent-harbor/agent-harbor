/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `host_grid` deterministic spatial layout (§5.3, `ICSR-AREQ6`):
 *   - Partitions sessions by fleet `host`
 *   - Uses horizontal swimlanes when `hosts <= hostTileThreshold` (default: 8),
 *     or a balanced 2D host tile grid when `hosts > 8`
 *   - Packs each host's sessions chronologically left-to-right into non-overlapping
 *     tracks with a host header rail (`ClusterHalo` with `kind: 'host'`).
 */

import type { HostEntry, ReplayManifest, SessionEntry } from '../codec/manifest';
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
const DEFAULT_LANE_PADDING = 44;
const DEFAULT_LANE_HEADER_HEIGHT = 64;
const DEFAULT_LANE_MARGIN = 140;
const DEFAULT_HOST_TILE_THRESHOLD = 8;

interface LocalHostPane {
  session: SessionEntry;
  x: number;
  y: number;
  width: number;
  height: number;
  laneIndex: number;
}

interface PackedHostLane {
  hostId: string;
  label: string;
  subtitle: string;
  color: string;
  localPanes: LocalHostPane[];
  boxWidth: number;
  boxHeight: number;
  headerHeight: number;
}

/**
 * Pack a single host's chronologically sorted sessions into non-overlapping
 * horizontal tracks (left-to-right shelves), guaranteeing zero overlaps.
 */
function packHostTracks(
  sessions: readonly SessionEntry[],
  gutter: number,
  targetAspectRatio: number,
  laneIndex: number,
): { panes: LocalHostPane[]; width: number; height: number } {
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

  const targetWidth = Math.max(maxPaneWidth, Math.ceil(Math.sqrt(totalArea * targetAspectRatio)));

  const placed: LocalHostPane[] = [];
  let rowY = 0;
  let rowHeight = 0;
  let cursorX = 0;
  let maxWidth = 0;

  for (let i = 0; i < sessions.length; i++) {
    const session = sessions[i]!;
    const sz = sizes[i]!;

    if (cursorX > 0 && cursorX + sz.width > targetWidth) {
      rowY += rowHeight + gutter;
      rowHeight = 0;
      cursorX = 0;
    }

    placed.push({
      session,
      x: cursorX,
      y: rowY,
      width: sz.width,
      height: sz.height,
      laneIndex,
    });

    cursorX += sz.width + gutter;
    if (cursorX - gutter > maxWidth) {
      maxWidth = cursorX - gutter;
    }
    if (sz.height > rowHeight) {
      rowHeight = sz.height;
    }
  }

  return {
    panes: placed,
    width: maxWidth,
    height: rowY + rowHeight,
  };
}

/**
 * Compute the deterministic non-overlapping `host_grid` spatial layout.
 */
export function computeHostGridLayout(
  manifest: ReplayManifest,
  options: LayoutOptions = {},
): SpatialLayoutResult {
  const gutter = Math.max(8, options.gutter ?? DEFAULT_GUTTER);
  const lanePadding = Math.max(16, options.clusterPadding ?? DEFAULT_LANE_PADDING);
  const laneMargin = Math.max(40, options.hostLaneMargin ?? DEFAULT_LANE_MARGIN);
  const tileThreshold = Math.max(1, options.hostTileThreshold ?? DEFAULT_HOST_TILE_THRESHOLD);
  const headerHeight = DEFAULT_LANE_HEADER_HEIGHT;

  const panes = new Map<string, LayoutPositionedPane>();
  const clusters: ClusterHalo[] = [];

  if (manifest.sessions.length === 0) {
    return {
      mode: 'host_grid',
      panes,
      bounds: { x: 0, y: 0, width: 0, height: 0 },
      clusters,
      edges: [],
      timeRings: [],
    };
  }

  // Group sessions by host ID.
  const grouped = new Map<string, SessionEntry[]>();
  for (const session of manifest.sessions) {
    const key = session.host || 'unknown-host';
    let list = grouped.get(key);
    if (!list) {
      list = [];
      grouped.set(key, list);
    }
    list.push(session);
  }

  // Deterministic ordering: manifest.hosts[] order first, then any additional hosts sorted.
  const hostMeta = new Map<string, HostEntry>();
  const orderedHostIds: string[] = [];
  const seen = new Set<string>();
  for (const h of manifest.hosts) {
    hostMeta.set(h.id, h);
    if (grouped.has(h.id) && !seen.has(h.id)) {
      orderedHostIds.push(h.id);
      seen.add(h.id);
    }
  }
  const extraHosts = Array.from(grouped.keys())
    .filter(id => !seen.has(id))
    .sort((a, b) => a.localeCompare(b));
  orderedHostIds.push(...extraHosts);

  const useTiledGrid = orderedHostIds.length > tileThreshold;
  const targetAspect = useTiledGrid ? 1.45 : 3.2;

  const packedLanes: PackedHostLane[] = [];
  for (let idx = 0; idx < orderedHostIds.length; idx++) {
    const hostId = orderedHostIds[idx]!;
    const sessions = grouped
      .get(hostId)!
      .slice()
      .sort(
        (a, b) => a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id),
      );

    const meta = hostMeta.get(hostId);
    const packed = packHostTracks(sessions, gutter, targetAspect, idx);
    const skewLabel =
      meta && meta.clock_skew_ms !== 0
        ? ` · skew ${meta.clock_skew_ms > 0 ? '+' : ''}${meta.clock_skew_ms}ms`
        : '';

    packedLanes.push({
      hostId,
      label: meta ? `${meta.label} (${meta.id})` : hostId,
      subtitle: `${sessions.length} session${sessions.length === 1 ? '' : 's'}${skewLabel}`,
      color: pickClusterColor(idx),
      localPanes: packed.panes,
      boxWidth: packed.width + lanePadding * 2,
      boxHeight: headerHeight + packed.height + lanePadding * 2,
      headerHeight,
    });
  }

  if (!useTiledGrid) {
    // Horizontal swimlanes stacked vertically, stretched to uniform lane width for clean visual alignment.
    let uniformWidth = 0;
    for (const lane of packedLanes) {
      if (lane.boxWidth > uniformWidth) uniformWidth = lane.boxWidth;
    }

    let cursorY = 0;
    for (const lane of packedLanes) {
      const boxX = 0;
      const boxY = cursorY;
      const paneOriginX = boxX + lanePadding;
      const paneOriginY = boxY + lanePadding + lane.headerHeight;
      const sessionIds: string[] = [];

      for (const lp of lane.localPanes) {
        sessionIds.push(lp.session.session_id);
        panes.set(lp.session.session_id, {
          sessionId: lp.session.session_id,
          x: paneOriginX + lp.x,
          y: paneOriginY + lp.y,
          width: lp.width,
          height: lp.height,
          clusterId: lane.hostId,
          laneIndex: lp.laneIndex,
        });
      }

      clusters.push({
        id: lane.hostId,
        kind: 'host',
        label: lane.label,
        subtitle: lane.subtitle,
        color: lane.color,
        rect: {
          x: boxX,
          y: boxY,
          width: uniformWidth,
          height: lane.boxHeight,
        },
        headerHeight: lane.headerHeight,
        sessionIds,
      });

      cursorY += lane.boxHeight + laneMargin;
    }
  } else {
    // 2D tiled host grid when hosts > hostTileThreshold (8).
    const gridCols = Math.max(2, Math.ceil(Math.sqrt(packedLanes.length * 1.3)));
    const gridRows = Math.ceil(packedLanes.length / gridCols);
    const colWidths = new Array<number>(gridCols).fill(0);
    const rowHeights = new Array<number>(gridRows).fill(0);

    for (let i = 0; i < packedLanes.length; i++) {
      const lane = packedLanes[i]!;
      const col = i % gridCols;
      const row = Math.floor(i / gridCols);
      if (lane.boxWidth > colWidths[col]!) colWidths[col] = lane.boxWidth;
      if (lane.boxHeight > rowHeights[row]!) rowHeights[row] = lane.boxHeight;
    }

    const colOffsets: number[] = [];
    let ox = 0;
    for (let c = 0; c < gridCols; c++) {
      colOffsets.push(ox);
      ox += colWidths[c]! + laneMargin;
    }

    const rowOffsets: number[] = [];
    let oy = 0;
    for (let r = 0; r < gridRows; r++) {
      rowOffsets.push(oy);
      oy += rowHeights[r]! + laneMargin;
    }

    for (let i = 0; i < packedLanes.length; i++) {
      const lane = packedLanes[i]!;
      const col = i % gridCols;
      const row = Math.floor(i / gridCols);
      const boxX = colOffsets[col]!;
      const boxY = rowOffsets[row]!;
      const paneOriginX = boxX + lanePadding;
      const paneOriginY = boxY + lanePadding + lane.headerHeight;
      const sessionIds: string[] = [];

      for (const lp of lane.localPanes) {
        sessionIds.push(lp.session.session_id);
        panes.set(lp.session.session_id, {
          sessionId: lp.session.session_id,
          x: paneOriginX + lp.x,
          y: paneOriginY + lp.y,
          width: lp.width,
          height: lp.height,
          clusterId: lane.hostId,
          laneIndex: lp.laneIndex,
        });
      }

      clusters.push({
        id: lane.hostId,
        kind: 'host',
        label: lane.label,
        subtitle: lane.subtitle,
        color: lane.color,
        rect: {
          x: boxX,
          y: boxY,
          width: lane.boxWidth,
          height: lane.boxHeight,
        },
        headerHeight: lane.headerHeight,
        sessionIds,
      });
    }
  }

  return {
    mode: 'host_grid',
    panes,
    bounds: computeUnionBounds(panes.values(), clusters),
    clusters,
    edges: [],
    timeRings: [],
  };
}
