/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Snapshot Browser ViewModel Tests
 *
 * Pure unit tests for snapshot-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { FsSnapshot, FsProviderStatus } from '@agent-harbor/rest-client';
import {
  getProviderIcon,
  getProviderLabel,
  formatSnapshotSize,
  formatStorageSize,
  getSnapshotAge,
  buildSnapshotTree,
  calculateStorageUsage,
} from '../snapshot-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createSnapshot(overrides: Partial<FsSnapshot> = {}): FsSnapshot {
  return {
    id: 'snap-1',
    sessionId: 'session-1',
    label: 'Initial',
    provider: 'agentfs',
    createdAt: '2026-04-16T12:00:00Z',
    isBranchPoint: false,
    ...overrides,
  };
}

function createProviderStatus(overrides: Partial<FsProviderStatus> = {}): FsProviderStatus {
  return {
    provider: 'agentfs',
    available: true,
    snapshotCount: 6,
    ...overrides,
  };
}

// =============================================================================
// getProviderIcon
// =============================================================================

describe('getProviderIcon', () => {
  it('returns icon for agentfs', () => {
    expect(getProviderIcon('agentfs')).toBe('layers');
  });

  it('returns icon for zfs', () => {
    expect(getProviderIcon('zfs')).toBe('database');
  });

  it('returns icon for btrfs', () => {
    expect(getProviderIcon('btrfs')).toBe('hard-drive');
  });

  it('returns icon for git', () => {
    expect(getProviderIcon('git')).toBe('git-branch');
  });

  it('returns icon for overlay', () => {
    expect(getProviderIcon('overlay')).toBe('copy');
  });

  it('returns icon for copy', () => {
    expect(getProviderIcon('copy')).toBe('files');
  });
});

// =============================================================================
// getProviderLabel
// =============================================================================

describe('getProviderLabel', () => {
  it('returns label for agentfs', () => {
    expect(getProviderLabel('agentfs')).toBe('AgentFS');
  });

  it('returns label for zfs', () => {
    expect(getProviderLabel('zfs')).toBe('ZFS');
  });

  it('returns label for btrfs', () => {
    expect(getProviderLabel('btrfs')).toBe('Btrfs');
  });

  it('returns label for git', () => {
    expect(getProviderLabel('git')).toBe('Git');
  });

  it('returns label for overlay', () => {
    expect(getProviderLabel('overlay')).toBe('Overlay');
  });

  it('returns label for copy', () => {
    expect(getProviderLabel('copy')).toBe('Copy');
  });
});

// =============================================================================
// formatSnapshotSize
// =============================================================================

describe('formatSnapshotSize', () => {
  it('returns em-dash for undefined', () => {
    expect(formatSnapshotSize(undefined)).toBe('\u2014');
  });

  it('returns "0 B" for zero', () => {
    expect(formatSnapshotSize(0)).toBe('0 B');
  });

  it('formats bytes', () => {
    expect(formatSnapshotSize(512)).toBe('512 B');
  });

  it('formats kilobytes', () => {
    expect(formatSnapshotSize(1024)).toBe('1.0 KB');
  });

  it('formats megabytes', () => {
    expect(formatSnapshotSize(1024 * 1024 * 50)).toBe('50 MB');
  });

  it('formats gigabytes', () => {
    expect(formatSnapshotSize(1024 * 1024 * 1024 * 12.5)).toBe('13 GB');
  });

  it('formats small values with one decimal', () => {
    expect(formatSnapshotSize(1024 * 5.3)).toBe('5.3 KB');
  });

  it('formats terabytes', () => {
    expect(formatSnapshotSize(1024 * 1024 * 1024 * 1024 * 2)).toBe('2.0 TB');
  });
});

// =============================================================================
// formatStorageSize
// =============================================================================

describe('formatStorageSize', () => {
  it('formats used/total display', () => {
    const used = 1024 * 1024 * 1024 * 45.2;
    const total = 1024 * 1024 * 1024 * 200;
    const result = formatStorageSize(used, total);
    expect(result).toContain('/');
    expect(result).toContain('GB');
  });
});

// =============================================================================
// getSnapshotAge
// =============================================================================

describe('getSnapshotAge', () => {
  const now = new Date('2026-04-16T12:00:00Z');

  it('returns seconds ago for less than 1 minute', () => {
    expect(getSnapshotAge('2026-04-16T11:59:30Z', now)).toBe('30s ago');
  });

  it('returns minutes ago for less than 1 hour', () => {
    expect(getSnapshotAge('2026-04-16T11:58:00Z', now)).toBe('2m ago');
  });

  it('returns hours ago for less than 1 day', () => {
    expect(getSnapshotAge('2026-04-16T09:00:00Z', now)).toBe('3h ago');
  });

  it('returns days ago for less than 30 days', () => {
    expect(getSnapshotAge('2026-04-14T12:00:00Z', now)).toBe('2d ago');
  });

  it('returns months ago for less than 1 year', () => {
    expect(getSnapshotAge('2026-01-16T12:00:00Z', now)).toBe('3mo ago');
  });

  it('returns years ago for 365+ days', () => {
    expect(getSnapshotAge('2025-01-16T12:00:00Z', now)).toBe('1y ago');
  });
});

// =============================================================================
// buildSnapshotTree
// =============================================================================

describe('buildSnapshotTree', () => {
  it('returns empty array for empty input', () => {
    expect(buildSnapshotTree([])).toEqual([]);
  });

  it('builds a single root node', () => {
    const snapshots = [createSnapshot({ id: 'root' })];
    const tree = buildSnapshotTree(snapshots);
    expect(tree).toHaveLength(1);
    expect(tree[0].snapshot.id).toBe('root');
    expect(tree[0].children).toHaveLength(0);
    expect(tree[0].depth).toBe(0);
  });

  it('builds a linear chain', () => {
    const snapshots = [
      createSnapshot({ id: 'snap-1', parentId: undefined }),
      createSnapshot({ id: 'snap-2', parentId: 'snap-1' }),
      createSnapshot({ id: 'snap-3', parentId: 'snap-2' }),
    ];

    const tree = buildSnapshotTree(snapshots);
    expect(tree).toHaveLength(1);
    expect(tree[0].snapshot.id).toBe('snap-1');
    expect(tree[0].children).toHaveLength(1);
    expect(tree[0].children[0].snapshot.id).toBe('snap-2');
    expect(tree[0].children[0].children[0].snapshot.id).toBe('snap-3');
  });

  it('builds a branching tree', () => {
    const snapshots = [
      createSnapshot({ id: 'root' }),
      createSnapshot({ id: 'child-a', parentId: 'root' }),
      createSnapshot({ id: 'child-b', parentId: 'root' }),
    ];

    const tree = buildSnapshotTree(snapshots);
    expect(tree).toHaveLength(1);
    expect(tree[0].children).toHaveLength(2);
  });

  it('keeps same depth for linear chains (no branching)', () => {
    const snapshots = [
      createSnapshot({ id: 'root' }),
      createSnapshot({ id: 'child', parentId: 'root' }),
      createSnapshot({ id: 'grandchild', parentId: 'child' }),
    ];

    const tree = buildSnapshotTree(snapshots);
    expect(tree[0].depth).toBe(0);
    expect(tree[0].children[0].depth).toBe(0);
    expect(tree[0].children[0].children[0].depth).toBe(0);
  });

  it('increases depth only at branch points (multiple children)', () => {
    const snapshots = [
      createSnapshot({ id: 'root' }),
      createSnapshot({ id: 'child-a', parentId: 'root' }),
      createSnapshot({ id: 'child-b', parentId: 'root' }),
      createSnapshot({ id: 'grandchild-a', parentId: 'child-a' }),
    ];

    const tree = buildSnapshotTree(snapshots);
    expect(tree[0].depth).toBe(0);
    // root has 2 children, so they get depth+1
    expect(tree[0].children[0].depth).toBe(1);
    expect(tree[0].children[1].depth).toBe(1);
    // child-a has 1 child, so grandchild keeps same depth
    expect(tree[0].children[0].children[0].depth).toBe(1);
  });

  it('handles orphaned nodes as roots', () => {
    const snapshots = [
      createSnapshot({ id: 'snap-1', parentId: 'nonexistent' }),
      createSnapshot({ id: 'snap-2', parentId: undefined }),
    ];

    const tree = buildSnapshotTree(snapshots);
    expect(tree).toHaveLength(2);
  });

  it('handles multiple root nodes', () => {
    const snapshots = [createSnapshot({ id: 'root-1' }), createSnapshot({ id: 'root-2' })];

    const tree = buildSnapshotTree(snapshots);
    expect(tree).toHaveLength(2);
  });
});

// =============================================================================
// calculateStorageUsage
// =============================================================================

describe('calculateStorageUsage', () => {
  it('calculates percentage and label', () => {
    const status = createProviderStatus({
      usedSpace: 1024 * 1024 * 1024 * 50,
      totalSpace: 1024 * 1024 * 1024 * 200,
    });

    const result = calculateStorageUsage(status);
    expect(result.percent).toBe(25);
    expect(result.label).toContain('/');
  });

  it('returns zero for missing space data', () => {
    const status = createProviderStatus({ usedSpace: undefined, totalSpace: undefined });
    const result = calculateStorageUsage(status);
    expect(result.percent).toBe(0);
    expect(result.label).toBe('Unknown');
  });

  it('rounds percentage to nearest integer', () => {
    const status = createProviderStatus({
      usedSpace: 33,
      totalSpace: 100,
    });

    const result = calculateStorageUsage(status);
    expect(result.percent).toBe(33);
  });

  it('handles full storage', () => {
    const status = createProviderStatus({
      usedSpace: 1024 * 1024 * 1024 * 200,
      totalSpace: 1024 * 1024 * 1024 * 200,
    });

    const result = calculateStorageUsage(status);
    expect(result.percent).toBe(100);
  });
});
