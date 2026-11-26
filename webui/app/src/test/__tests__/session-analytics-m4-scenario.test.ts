/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M4 — scenario test (fake time).
 *
 * scenario_webui_task_details_chips_and_reclaim: a multi-step flow that mirrors
 * the Task Details interaction without a browser:
 *   1. the header health chips render from session data (footprint + events);
 *   2. opening the Snapshot Browser builds the reclamation store from the same
 *      recorded-change data;
 *   3. selecting recorded changes and reclaiming (an async network boundary
 *      driven under fake time) removes them, recomputes the footprint, and the
 *      re-derived "changes recorded · S MB" chip updates live.
 *
 * The reclaim network boundary is the only mocked seam; time is faked so the
 * async reclaim is deterministic (per `docs/contributors/Designing-Automated-Tests.md`).
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import type {
  SessionFsSnapshot,
  SessionSnapshotFootprint,
  ReclaimSessionFsSnapshotsResponse,
} from '@agent-harbor/rest-client';
import {
  deriveTaskHealthChips,
  readPreventedHaltsPublication,
} from '@agent-harbor/webui-shared/viewmodel/task-health-chips-vm';
import {
  SnapshotBrowserStore,
  type ReclaimFn,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-browser-store';

const MB = 1024 * 1024;

const SESSION_ID = 'scenario-session-1';

// The session event stream as the host serves it: the objective source events
// interleaved with the host's prevented-halts PUBLICATIONS, which are the only
// thing this page reads for the chip (PHM-AREQ1). The retried rate-limit
// record publishes nothing, because the dedup lives in the host.
const SESSION_EVENTS: Record<string, unknown>[] = [
  { type: 'session_resumed', deliverer: 'manager', timestamp: 1000 },
  { type: 'prevented_halts', count: 1, timestamp: 1000 },
  { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'req-1', attempts: 2, timestamp: 1100 },
  { type: 'prevented_halts', count: 2, timestamp: 1100 },
  { type: 'proxy_rate_limit_absorbed', upstreamRequestId: 'req-1', attempts: 3, timestamp: 1150 },
  { type: 'anti_halting_resume_confirmed', interventionId: 'inc-9', timestamp: 1200 },
  { type: 'prevented_halts', count: 3, timestamp: 1200 },
  { type: 'thought' }, // ignored
];

/** The page's holding rule: the last publication on the stream wins. */
function heldPreventedHalts(events: ReadonlyArray<Record<string, unknown>>): number {
  let held: number | undefined;
  for (const event of events) {
    const published = readPreventedHaltsPublication(event);
    if (published !== undefined) held = published;
  }
  return held ?? 0;
}

const RECORDED_CHANGES: SessionFsSnapshot[] = [
  {
    id: 'chg-1',
    ts: 1,
    label: 'edit config',
    provider: 'zfs',
    snapshot: { id: 'r1', contentId: 'c1', sizeBytes: 0, createdAt: '2026-07-01T00:00:00Z' },
    nominalBytes: 200 * MB,
    reclaimableBytes: 150 * MB,
    reportability: 'reportable',
    branchable: true,
    usedInBranches: [],
  },
  {
    id: 'chg-2',
    ts: 2,
    label: 'run tests',
    provider: 'zfs',
    snapshot: { id: 'r2', contentId: 'c2', sizeBytes: 0, createdAt: '2026-07-01T00:01:00Z' },
    nominalBytes: 212 * MB,
    reclaimableBytes: 100 * MB,
    reportability: 'reportable',
    branchable: true,
    usedInBranches: [],
  },
  {
    id: 'chg-3',
    ts: 3,
    label: 'active worktree',
    provider: 'zfs',
    snapshot: { id: 'r3', contentId: 'c3', sizeBytes: 0, createdAt: '2026-07-01T00:02:00Z' },
    nominalBytes: 100 * MB,
    reportability: 'reportable',
    pinned: true,
    pinnedReason: 'active',
    branchable: false,
    usedInBranches: [],
  },
];

const INITIAL_FOOTPRINT: SessionSnapshotFootprint = {
  snapshotCount: 3,
  totalNominalBytes: 512 * MB,
  totalReclaimableBytes: 250 * MB,
  reclaimableReportable: true,
};

describe('scenario_webui_task_details_chips_and_reclaim', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('renders chips, opens the browser, reclaims, and updates the changes chip live', async () => {
    // ---- Step 1: header health chips render from session data ----
    const preventedHalts = heldPreventedHalts(SESSION_EVENTS);
    expect(preventedHalts).toBe(3);

    let footprint = INITIAL_FOOTPRINT;
    const deriveChips = () =>
      deriveTaskHealthChips({
        sessionId: SESSION_ID,
        preventedHalts,
        changesRecorded: footprint.snapshotCount,
        diskBytes: footprint.totalNominalBytes,
      });

    let chips = deriveChips();
    expect(chips.haltsPrevented.label).toBe('3 halts prevented');
    expect(chips.changesRecorded.label).toBe('3 changes recorded · 512 MB');
    // The changes chip deep-links to the Snapshot Browser.
    expect(chips.changesRecorded.nav.target).toBe('snapshot-browser');

    // ---- Step 2: activating the changes chip opens the browser ----
    let browserOpen = false;
    if (chips.changesRecorded.nav.target === 'snapshot-browser') {
      browserOpen = true;
    }
    expect(browserOpen).toBe(true);

    // The Snapshot Browser builds its reclamation store from the same data.
    // The reclaim boundary resolves after a fake-timer delay (network latency).
    const reclaim: ReclaimFn = (snapshotIds: string[]) =>
      new Promise<ReclaimSessionFsSnapshotsResponse>(resolve => {
        setTimeout(() => {
          const deleted = snapshotIds.filter(id => id !== 'chg-3');
          const freed = 200 * MB + 212 * MB; // nominal of chg-1 + chg-2
          resolve({
            deleted,
            rejected: [],
            footprint: {
              snapshotCount: INITIAL_FOOTPRINT.snapshotCount - deleted.length,
              totalNominalBytes: INITIAL_FOOTPRINT.totalNominalBytes - freed,
              totalReclaimableBytes: 0,
              reclaimableReportable: true,
            },
          });
        }, 500);
      });

    const store = new SnapshotBrowserStore({
      sessionId: SESSION_ID,
      snapshots: RECORDED_CHANGES,
      footprint,
      totalSpaceBytes: 2048 * MB,
      reclaim,
    });

    // ---- Step 3: select recorded changes (pinned row rejected) and reclaim ----
    store.selectAll(); // selects chg-1 + chg-2 only (chg-3 pinned)
    expect(store.selectedIds.sort()).toEqual(['chg-1', 'chg-2']);
    expect(store.bytesToFree).toBe(150 * MB + 100 * MB); // reclaimable bytes
    expect(store.storageBar.snapshotCount).toBe(3);

    const reclaimPromise = store.reclaimSelected();
    expect(store.isReclaiming).toBe(true);

    // Advance fake time so the network boundary resolves.
    await vi.advanceTimersByTimeAsync(500);
    const outcome = await reclaimPromise;

    expect(outcome?.deleted.sort()).toEqual(['chg-1', 'chg-2']);
    expect(store.snapshots.map(s => s.id)).toEqual(['chg-3']);
    expect(store.storageBar.snapshotCount).toBe(1);

    // The parent applies the recomputed footprint; the chip re-derives live.
    footprint = outcome!.footprint;
    chips = deriveChips();
    expect(chips.changesRecorded.count).toBe(1);
    // `formatChangesRecordedLabel` correctly emits singular "change" when
    // count === 1 (spec fixes the "N changes" phrase for the general N case;
    // English grammar picks singular at N === 1 and the code does too).
    expect(chips.changesRecorded.label).toBe('1 change recorded · 100 MB');
    // Halts chip is unaffected by reclaim.
    expect(chips.haltsPrevented.label).toBe('3 halts prevented');
  });
});
