/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spatial layout dispatcher & public exports for all 4 deterministic
 * non-overlapping layouts (`ICSR-AREQ6`, §5.3).
 */

import type { ReplayManifest } from '../codec/manifest';
import { computeHierarchyTreeLayout } from './hierarchy-tree';
import { computeHostGridLayout } from './host-grid';
import { computeMilestoneClusterLayout } from './milestone-cluster';
import { computeTimelineSpiralLayout } from './timeline-spiral';
import type { LayoutMode, LayoutOptions, SpatialLayoutResult } from './types';

export * from './types';
export { computeMilestoneClusterLayout } from './milestone-cluster';
export { computeHostGridLayout } from './host-grid';
export { computeHierarchyTreeLayout } from './hierarchy-tree';
export { computeTimelineSpiralLayout } from './timeline-spiral';

/**
 * Dispatch to one of the four deterministic non-overlapping spatial layouts:
 *   - `'milestone_cluster'`
 *   - `'host_grid'`
 *   - `'hierarchy_tree'`
 *   - `'timeline_spiral'`
 */
export function computeSpatialLayout(
  manifest: ReplayManifest,
  mode: LayoutMode,
  options: LayoutOptions = {},
): SpatialLayoutResult {
  switch (mode) {
    case 'milestone_cluster':
      return computeMilestoneClusterLayout(manifest, options);
    case 'host_grid':
      return computeHostGridLayout(manifest, options);
    case 'hierarchy_tree':
      return computeHierarchyTreeLayout(manifest, options);
    case 'timeline_spiral':
      return computeTimelineSpiralLayout(manifest, options);
  }
}

/**
 * Build a `LayoutProvider` callback compatible with `CanvasReplayScene` for a
 * given spatial layout mode and options.
 */
export function createLayoutProvider(
  mode: LayoutMode,
  options: LayoutOptions = {},
): (manifest: ReplayManifest) => SpatialLayoutResult {
  return (manifest: ReplayManifest) => computeSpatialLayout(manifest, mode, options);
}
