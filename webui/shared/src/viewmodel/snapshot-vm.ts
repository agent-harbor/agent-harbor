/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Snapshot Browser ViewModel
 *
 * Pure helper functions for AgentHarborFS snapshot browser display logic in the WebUI.
 * These functions transform API-level snapshot data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getProviderIcon, buildSnapshotTree, formatSnapshotSize } from './snapshot-vm.js';
 *
 * const icon = getProviderIcon('zfs');
 * const tree = buildSnapshotTree(snapshots);
 * const size = formatSnapshotSize(1024 * 1024 * 50);
 * ```
 */

import { format, t } from '../l10n';
import type {
  FsSnapshot,
  FsSnapshotProvider,
  FsProviderStatus,
  FsBranch,
  SessionFsSnapshot,
  AgentHarborFsBranchInfo,
} from '@agent-harbor/rest-client';

// =============================================================================
// Tree Node Type
// =============================================================================

/**
 * A snapshot node in a tree structure, with children derived from parentId relationships.
 */
export interface SnapshotTreeNode {
  snapshot: FsSnapshot;
  children: SnapshotTreeNode[];
  depth: number;
}

// =============================================================================
// Provider Display Helpers
// =============================================================================

/**
 * Returns an icon identifier for a snapshot provider.
 *
 * @param provider - Snapshot provider type
 * @returns Icon name suitable for the design system
 */
export function getProviderIcon(provider: FsSnapshotProvider): string {
  switch (provider) {
    case 'agentharborfs':
      return 'layers';
    case 'zfs':
      return 'database';
    case 'btrfs':
      return 'hard-drive';
    case 'git':
      return 'git-branch';
    case 'overlay':
      return 'copy';
    case 'copy':
      return 'files';
  }
}

/**
 * Returns a human-readable label for a snapshot provider.
 *
 * @param provider - Snapshot provider type
 * @returns Display label (e.g., "AgentHarborFS", "ZFS")
 */
export function getProviderLabel(provider: FsSnapshotProvider): string {
  switch (provider) {
    case 'agentharborfs':
      return 'AgentHarborFS';
    case 'zfs':
      return 'ZFS';
    case 'btrfs':
      return 'Btrfs';
    case 'git':
      return 'Git';
    case 'overlay':
      return format(t({ ctx: 'snapshot provider' })`Overlay`);
    case 'copy':
      return format(t({ ctx: 'snapshot provider' })`Copy`);
  }
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a byte count as a human-readable snapshot size.
 *
 * @param bytes - Size in bytes (undefined returns "—")
 * @returns Formatted size string (e.g., "12.5 MB")
 */
export function formatSnapshotSize(bytes: number | undefined): string {
  if (bytes === undefined || bytes === null) return '\u2014';
  if (bytes === 0) return '0 B';

  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const k = 1024;
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  const value = bytes / Math.pow(k, i);

  if (i === 0) return `${bytes} B`;
  return `${value.toFixed(value < 10 ? 1 : 0)} ${units[i]}`;
}

/**
 * Formats a storage size display showing used/total.
 *
 * @param bytes - Size in bytes
 * @returns Formatted storage string (e.g., "12.5 GB / 100 GB")
 */
export function formatStorageSize(usedBytes: number, totalBytes: number): string {
  return `${formatSnapshotSize(usedBytes)} / ${formatSnapshotSize(totalBytes)}`;
}

/**
 * Returns the relative age of a snapshot.
 *
 * @param createdAt - ISO 8601 timestamp
 * @param now - Current time (injectable for testing)
 * @returns Relative time string (e.g., "2m ago", "1h ago")
 */
export function getSnapshotAge(createdAt: string, now?: Date): string {
  const created = new Date(createdAt);
  const current = now ?? new Date();
  const diffMs = current.getTime() - created.getTime();
  const diffSec = Math.floor(diffMs / 1000);

  // Compact relative ages; each unit is its own message so a translation can
  // pick its own abbreviation (and plural form, from the number).
  if (diffSec < 60) {
    const seconds = diffSec;
    return format(t({ comment: 'Snapshot age. seconds: whole seconds' })`${seconds}s ago`);
  }

  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) {
    const minutes = diffMin;
    return format(t({ comment: 'Snapshot age. minutes: whole minutes' })`${minutes}m ago`);
  }

  const diffHour = Math.floor(diffMin / 60);
  if (diffHour < 24) {
    const hours = diffHour;
    return format(t({ comment: 'Snapshot age. hours: whole hours' })`${hours}h ago`);
  }

  const diffDay = Math.floor(diffHour / 24);
  if (diffDay < 30) {
    const days = diffDay;
    return format(t({ comment: 'Snapshot age. days: whole days' })`${days}d ago`);
  }

  const diffMonth = Math.floor(diffDay / 30);
  if (diffMonth < 12) {
    const months = diffMonth;
    return format(t({ comment: 'Snapshot age. months: whole months' })`${months}mo ago`);
  }

  const years = Math.floor(diffDay / 365);
  return format(t({ comment: 'Snapshot age. years: whole years' })`${years}y ago`);
}

// =============================================================================
// Recorded-changes → SnapshotBrowser mapping (Session-Analytics M4 shape →
// SnapshotBrowser view model)
// =============================================================================

/**
 * Map a single session recorded-change (`SessionFsSnapshot`, the SA M2 shape
 * returned by `GET /sessions/:id/fs-snapshots`) onto the `FsSnapshot` view
 * model the `SnapshotBrowser` renders.
 *
 * Extracted so the authenticated Task Details viewer and the read-only shared
 * viewer produce identical `snapshots` props (no drift). A change is treated as
 * a branch point only when it is already used by at least one branch.
 */
export function sessionFsSnapshotToBrowserSnapshot(
  change: SessionFsSnapshot,
  sessionId: string,
): FsSnapshot {
  return {
    id: change.id,
    sessionId,
    label: change.label,
    provider: change.provider as FsSnapshotProvider,
    createdAt: change.snapshot.createdAt,
    size: change.nominalBytes,
    isBranchPoint: (change.usedInBranches?.length ?? 0) > 0,
  };
}

/** Map a list of recorded changes onto the `SnapshotBrowser` `snapshots` prop. */
export function sessionFsSnapshotsToBrowserSnapshots(
  changes: readonly SessionFsSnapshot[],
  sessionId: string,
): FsSnapshot[] {
  return changes.map(change => sessionFsSnapshotToBrowserSnapshot(change, sessionId));
}

/**
 * Derive the `SnapshotBrowser` `providerStatus` prop from a session's recorded
 * changes, mirroring the authenticated viewer: the provider is taken from the
 * first recorded change (defaulting to AgentHarborFS), the surface is reported
 * available, and the count prefers the footprint's `snapshotCount` when known.
 */
export function sessionFsSnapshotsToProviderStatus(
  changes: readonly SessionFsSnapshot[],
  snapshotCount?: number,
): FsProviderStatus {
  return {
    provider: changes[0]?.provider ?? 'agentharborfs',
    available: true,
    snapshotCount: snapshotCount ?? changes.length,
  };
}

// =============================================================================
// Branch-list → SnapshotBrowser mapping (`GET /branches?sessionId=…` →
// SnapshotBrowser `branches` view model)
// =============================================================================

/**
 * Map a single AgentHarborFS branch (`AgentHarborFsBranchInfo`, the shape returned by
 * `GET /branches?sessionId=…` / `apiClient.listAgentHarborFsBranches`) onto the
 * `FsBranch` view model the `SnapshotBrowser`'s side-panel renders.
 *
 * Extracted so the authenticated Task Details viewer and the read-only shared
 * viewer produce identical `branches` props (no drift). The list response has no
 * explicit snapshot count, so it is derived sensibly from the distinct snapshot
 * references the branch carries: `1` when the head equals the base (nothing new
 * committed on the branch yet), otherwise `2` (base + head). The branch name is
 * optional on the wire; the branch id is used as a stable fallback label.
 */
export function agentHarborFsBranchInfoToBrowserBranch(info: AgentHarborFsBranchInfo): FsBranch {
  return {
    id: info.id,
    name: info.name ?? info.id,
    headSnapshotId: info.headSnapshot.id,
    createdAt: info.createdAt,
    snapshotCount: info.headSnapshot.id === info.baseSnapshot.id ? 1 : 2,
  };
}

/** Map a branch-list response's branches onto the `SnapshotBrowser` `branches` prop. */
export function agentHarborFsBranchesToBrowserBranches(
  branches: readonly AgentHarborFsBranchInfo[],
): FsBranch[] {
  return branches.map(agentHarborFsBranchInfoToBrowserBranch);
}

// =============================================================================
// Tree Building
// =============================================================================

/**
 * Builds a tree structure from a flat list of snapshots using parentId relationships.
 *
 * @param snapshots - Flat array of snapshots
 * @returns Array of root tree nodes
 */
export function buildSnapshotTree(snapshots: FsSnapshot[]): SnapshotTreeNode[] {
  if (snapshots.length === 0) return [];

  const nodeMap = new Map<string, SnapshotTreeNode>();

  // Create nodes for all snapshots
  for (const snapshot of snapshots) {
    nodeMap.set(snapshot.id, { snapshot, children: [], depth: 0 });
  }

  const roots: SnapshotTreeNode[] = [];

  // Build parent-child relationships
  for (const snapshot of snapshots) {
    const node = nodeMap.get(snapshot.id)!;
    if (snapshot.parentId && nodeMap.has(snapshot.parentId)) {
      const parent = nodeMap.get(snapshot.parentId)!;
      parent.children.push(node);
    } else {
      roots.push(node);
    }
  }

  // Set depths via BFS.
  // Only increase depth when a parent has multiple children (actual branching).
  // Linear chains (single child) keep the same depth to avoid progressive indentation.
  const queue: SnapshotTreeNode[] = [...roots];
  while (queue.length > 0) {
    const node = queue.shift()!;
    const isBranching = node.children.length > 1;
    for (const child of node.children) {
      child.depth = isBranching ? node.depth + 1 : node.depth;
      queue.push(child);
    }
  }

  return roots;
}

// =============================================================================
// Storage Calculations
// =============================================================================

/**
 * Calculates storage usage percentage and label from provider status.
 *
 * @param status - Provider status with space information
 * @returns Object with percent (0-100) and formatted label
 */
export function calculateStorageUsage(status: FsProviderStatus): {
  percent: number;
  label: string;
} {
  if (!status.totalSpace || !status.usedSpace) {
    return { percent: 0, label: format(t({ ctx: 'storage usage' })`Unknown`) };
  }

  const percent = Math.round((status.usedSpace / status.totalSpace) * 100);
  const label = formatStorageSize(status.usedSpace, status.totalSpace);

  return { percent, label };
}
