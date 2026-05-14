/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature Catalog ViewModel — Design Structure Matrix (DSM) approach
 *
 * Instead of a node-edge graph (which gets cluttered), the feature catalog
 * is visualized as a DSM (adjacency matrix) — a compact, Tufte-inspired
 * representation where:
 *
 * - Rows and columns are features (topologically sorted)
 * - Cell (i,j) is marked if feature i depends on feature j
 * - Dependencies form a lower-triangular pattern in a well-ordered system
 * - No edge crossings, scales to 50+ features, high data-ink ratio
 *
 * See: https://en.wikipedia.org/wiki/Design_structure_matrix
 */

// =============================================================================
// Types
// =============================================================================

export type FeatureStatus = 'proposed' | 'approved' | 'in_progress' | 'completed' | 'deferred';
/** P1 (highest) through P10 (lowest/de-prioritized) */
export type FeaturePriority = 'P1' | 'P2' | 'P3' | 'P4' | 'P5' | 'P6' | 'P7' | 'P8' | 'P9' | 'P10';

/** Coarse mode shows only these 5 levels */
export const COARSE_PRIORITIES: FeaturePriority[] = ['P1', 'P3', 'P5', 'P7', 'P10'];
/** Fine mode shows all 10 levels */
export const FINE_PRIORITIES: FeaturePriority[] = [
  'P1',
  'P2',
  'P3',
  'P4',
  'P5',
  'P6',
  'P7',
  'P8',
  'P9',
  'P10',
];
export type FeatureComplexity = 'trivial' | 'low' | 'medium' | 'high' | 'very_high';

export interface FeatureEntry {
  id: string;
  name: string;
  description: string;
  status: FeatureStatus;
  priority: FeaturePriority;
  complexity: FeatureComplexity;
  dependsOn: string[];
  milestone?: string;
  acceptanceCriteria?: string[];
}

// =============================================================================
// DSM Layout
// =============================================================================

export interface DSMCell {
  /** Row feature depends on column feature */
  isDependency: boolean;
  /** Column feature depends on row feature (reverse) */
  isReverseDependency: boolean;
}

export interface DSMLayout {
  /** Features in topologically sorted order */
  features: FeatureEntry[];
  /** Matrix: cells[row][col] */
  cells: DSMCell[][];
  /** Feature index lookup */
  indexOf: Map<string, number>;
}

/**
 * Build a DSM layout from features.
 * Features are topologically sorted so dependencies form a
 * lower-triangular pattern.
 */
export function buildDSM(features: FeatureEntry[]): DSMLayout {
  // Topological sort
  const sorted = topologicalSort(features);
  const indexOf = new Map<string, number>();
  sorted.forEach((f, i) => indexOf.set(f.id, i));

  // Build adjacency matrix
  const n = sorted.length;
  const cells: DSMCell[][] = [];

  for (let row = 0; row < n; row++) {
    const rowCells: DSMCell[] = [];
    const rowFeature = sorted[row]!;

    for (let col = 0; col < n; col++) {
      const colFeature = sorted[col]!;
      rowCells.push({
        isDependency: rowFeature.dependsOn.includes(colFeature.id),
        isReverseDependency: colFeature.dependsOn.includes(rowFeature.id),
      });
    }
    cells.push(rowCells);
  }

  return { features: sorted, cells, indexOf };
}

// =============================================================================
// Topological Sort
// =============================================================================

function topologicalSort(features: FeatureEntry[]): FeatureEntry[] {
  const featureLookup = new Map(features.map(f => [f.id, f]));
  const visited = new Set<string>();
  const sorted: FeatureEntry[] = [];
  const visiting = new Set<string>();

  function visit(id: string) {
    if (visited.has(id) || visiting.has(id)) return;
    visiting.add(id);

    const feature = featureLookup.get(id);
    if (!feature) return;

    for (const depId of feature.dependsOn) {
      visit(depId);
    }

    visiting.delete(id);
    visited.add(id);
    sorted.push(feature);
  }

  // Sort by priority first so higher-priority features appear earlier within same depth
  const priorityOrder = (p: FeaturePriority): number => {
    const n = parseInt(p.slice(1), 10);
    return isNaN(n) ? 5 : n;
  };

  const byPriority = [...features].sort((a, b) => {
    const pa = priorityOrder(a.priority);
    const pb = priorityOrder(b.priority);
    return pa - pb;
  });

  for (const f of byPriority) {
    visit(f.id);
  }

  return sorted;
}

// =============================================================================
// Statistics
// =============================================================================

export interface FeatureCatalogStats {
  total: number;
  byStatus: Record<FeatureStatus, number>;
  /** Count of features at P1-P3 (high priority) */
  highPriorityCount: number;
  completionPercent: number;
  dependencyCount: number;
}

export function computeFeatureCatalogStats(features: FeatureEntry[]): FeatureCatalogStats {
  const byStatus: Record<FeatureStatus, number> = {
    proposed: 0,
    approved: 0,
    in_progress: 0,
    completed: 0,
    deferred: 0,
  };

  let dependencyCount = 0;
  let highPriorityCount = 0;
  for (const f of features) {
    byStatus[f.status]++;
    dependencyCount += f.dependsOn.length;
    const pNum = parseInt(f.priority.slice(1), 10);
    if (!isNaN(pNum) && pNum <= 3) highPriorityCount++;
  }

  const nonDeferred = features.filter(f => f.status !== 'deferred').length;
  const completed = byStatus.completed;
  const completionPercent = nonDeferred > 0 ? Math.round((completed / nonDeferred) * 100) : 0;

  return {
    total: features.length,
    byStatus,
    highPriorityCount,
    completionPercent,
    dependencyCount,
  };
}
