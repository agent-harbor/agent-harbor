/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M4 — Snapshot Browser reclamation store tests.
 *
 * Lowest-layer Vitest unit tests: the store handles multi-select + delete/
 * reclaim, rejects pinned rows, and updates the storage bar from the
 * server-recomputed footprint. The reclaim network boundary is stubbed.
 */

import { describe, it, expect, vi } from 'vitest';
import type {
  SessionFsSnapshot,
  SessionSnapshotFootprint,
  ReclaimSessionFsSnapshotsResponse,
} from '@agent-harbor/rest-client';
import {
  SnapshotBrowserStore,
  bytesToFreeForSelection,
  selectableSnapshotIds,
  snapshotFreeableBytes,
  deriveStorageBar,
  type ReclaimFn,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-browser-store';

const MB = 1024 * 1024;

function snap(overrides: Partial<SessionFsSnapshot> = {}): SessionFsSnapshot {
  return {
    id: 'snap',
    ts: 0,
    label: 'change',
    provider: 'zfs',
    snapshot: { id: 'ref', contentId: 'c', sizeBytes: 0, createdAt: '2026-07-01T00:00:00Z' },
    nominalBytes: 10 * MB,
    reclaimableBytes: 4 * MB,
    reportability: 'reportable',
    branchable: true,
    usedInBranches: [],
    ...overrides,
  };
}

function footprint(overrides: Partial<SessionSnapshotFootprint> = {}): SessionSnapshotFootprint {
  return {
    snapshotCount: 3,
    totalNominalBytes: 30 * MB,
    totalReclaimableBytes: 12 * MB,
    reclaimableReportable: true,
    ...overrides,
  };
}

const noopReclaim: ReclaimFn = async () => ({
  deleted: [],
  rejected: [],
  footprint: footprint(),
});

function makeStore(reclaim: ReclaimFn = noopReclaim) {
  const snapshots: SessionFsSnapshot[] = [
    snap({ id: 's1', nominalBytes: 10 * MB, reclaimableBytes: 4 * MB }),
    snap({ id: 's2', nominalBytes: 8 * MB, reclaimableBytes: 3 * MB }),
    // Pinned: the active snapshot — non-selectable.
    snap({ id: 's3', pinned: true, pinnedReason: 'active', nominalBytes: 12 * MB }),
  ];
  const store = new SnapshotBrowserStore({
    sessionId: 'sess-1',
    snapshots,
    footprint: footprint(),
    totalSpaceBytes: 100 * MB,
    reclaim,
  });
  return { store, reclaim };
}

describe('test_webui_snapshot_browser_store_delete_reclaim', () => {
  describe('pure helpers', () => {
    it('reports freeable bytes as reclaimable when present, else nominal', () => {
      expect(snapshotFreeableBytes(snap({ reclaimableBytes: 4 * MB }))).toBe(4 * MB);
      const noReclaim = snap({ nominalBytes: 7 * MB });
      delete noReclaim.reclaimableBytes;
      expect(snapshotFreeableBytes(noReclaim)).toBe(7 * MB);
    });

    it('lists only non-pinned ids as selectable', () => {
      const list = [snap({ id: 'a' }), snap({ id: 'b', pinned: true }), snap({ id: 'c' })];
      expect(selectableSnapshotIds(list)).toEqual(['a', 'c']);
    });

    it('sums freeable bytes for the selection, skipping pinned rows', () => {
      const list = [
        snap({ id: 'a', reclaimableBytes: 4 * MB }),
        snap({ id: 'b', pinned: true, reclaimableBytes: 5 * MB }),
      ];
      expect(bytesToFreeForSelection(list, ['a', 'b'])).toBe(4 * MB);
    });

    it('derives the storage bar including percent and reclaimable', () => {
      const bar = deriveStorageBar(footprint(), 100 * MB);
      expect(bar.snapshotCount).toBe(3);
      expect(bar.nominalLabel).toBe('30 MB');
      expect(bar.reclaimableLabel).toBe('12 MB');
      expect(bar.reclaimableReportable).toBe(true);
      expect(bar.percent).toBe(30);
      expect(bar.usageLabel).toBe('30 MB / 100 MB');
    });
  });

  describe('multi-select', () => {
    it('toggles selectable rows and sums bytes to free', () => {
      const { store } = makeStore();
      expect(store.toggle('s1')).toBe(true);
      expect(store.toggle('s2')).toBe(true);
      expect(store.selectedCount).toBe(2);
      expect(store.isSelected('s1')).toBe(true);
      expect(store.bytesToFree).toBe(7 * MB);

      // Toggling off works.
      expect(store.toggle('s1')).toBe(true);
      expect(store.selectedCount).toBe(1);
      expect(store.bytesToFree).toBe(3 * MB);
    });

    it('rejects selecting pinned rows', () => {
      const { store } = makeStore();
      expect(store.isSelectable('s3')).toBe(false);
      expect(store.toggle('s3')).toBe(false);
      expect(store.selectedCount).toBe(0);
      expect(store.isSelected('s3')).toBe(false);
    });

    it('selectAll selects only non-pinned rows', () => {
      const { store } = makeStore();
      store.selectAll();
      expect(store.selectedIds.sort()).toEqual(['s1', 's2']);
      expect(store.canReclaim).toBe(true);
      store.clearSelection();
      expect(store.selectedCount).toBe(0);
      expect(store.canReclaim).toBe(false);
    });
  });

  describe('reclaim', () => {
    it('deletes selected snapshots and updates footprint / storage bar live', async () => {
      const reclaim = vi.fn(
        async (_ids: string[]): Promise<ReclaimSessionFsSnapshotsResponse> => ({
          deleted: ['s1', 's2'],
          rejected: [],
          footprint: footprint({
            snapshotCount: 1,
            totalNominalBytes: 12 * MB,
            totalReclaimableBytes: 0,
          }),
        }),
      );
      const { store } = makeStore(reclaim);
      store.selectAll();
      expect(store.storageBar.snapshotCount).toBe(3);

      const outcome = await store.reclaimSelected();

      expect(reclaim).toHaveBeenCalledWith(['s1', 's2']);
      expect(outcome?.deleted).toEqual(['s1', 's2']);
      expect(store.snapshots.map(s => s.id)).toEqual(['s3']);
      expect(store.selectedCount).toBe(0);
      // Storage bar reflects the server-recomputed footprint.
      expect(store.storageBar.snapshotCount).toBe(1);
      expect(store.storageBar.nominalLabel).toBe('12 MB');
      expect(store.storageBar.percent).toBe(12);
    });

    it('retains rejected pinned snapshots and surfaces the rejection', async () => {
      const reclaim = vi.fn(
        async (_ids: string[]): Promise<ReclaimSessionFsSnapshotsResponse> => ({
          deleted: ['s1'],
          rejected: [{ id: 's2', reason: 'pinned', message: 'snapshot is pinned' }],
          footprint: footprint({ snapshotCount: 2, totalNominalBytes: 20 * MB }),
        }),
      );
      const { store } = makeStore(reclaim);
      store.toggle('s1');
      store.toggle('s2');

      const outcome = await store.reclaimSelected();

      expect(outcome?.rejected).toHaveLength(1);
      expect(store.lastRejected[0]?.id).toBe('s2');
      // s1 deleted; s2 (rejected) retained in the list and still selected.
      expect(store.snapshots.map(s => s.id)).toEqual(['s2', 's3']);
      expect(store.isSelected('s2')).toBe(true);
      expect(store.isSelected('s1')).toBe(false);
    });

    it('is a no-op with an empty selection', async () => {
      const reclaim = vi.fn(noopReclaim);
      const { store } = makeStore(reclaim);
      const outcome = await store.reclaimSelected();
      expect(outcome).toBeNull();
      expect(reclaim).not.toHaveBeenCalled();
    });
  });
});
