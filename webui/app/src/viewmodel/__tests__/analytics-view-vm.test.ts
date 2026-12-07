/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M5 — Analytics view ViewModel tests.
 *
 * `test_analytics_views_viewmodel` (WebUI lowest layer): the session/project/
 * global Analytics view-models derive the correct metric series and context
 * heatmap buckets from rolled-up data (`AnalyticsRollup`). Pure functions — no
 * DOM/SolidJS. The Rust twin of these assertions lives in
 * `crates/ah-analytics/src/views.rs` and `crates/ah-tui/src/view_model/`.
 */

import { describe, it, expect } from 'vitest';
import type { AnalyticsRollup } from '@agent-harbor/rest-client';
import {
  buildAnalyticsView,
  cellsForRole,
  bucketValue,
} from '@agent-harbor/webui-shared/viewmodel/analytics-view-vm';
import { HALTS_POPUP_FIXTURE } from '../../stand-ins/halts-popup';

const emptyFootprint = {
  snapshotCount: 0,
  totalNominalBytes: 0,
  totalReclaimableBytes: 0,
  reclaimableReportable: true,
};

describe('test_analytics_views_viewmodel', () => {
  it('parses key=value;key=value dimension buckets', () => {
    expect(bucketValue('role=implementation;project=proj-a', 'role')).toBe('implementation');
    expect(bucketValue('role=implementation;project=proj-a', 'project')).toBe('proj-a');
    expect(bucketValue('kind=proxy', 'model')).toBeUndefined();
  });

  it('derives every session-scope section from rolled-up records', () => {
    const rollup: AnalyticsRollup = {
      scope: 'session',
      scopeId: 's1',
      counters: [
        { metric: 'prevented_halt', bucket: 'leaf=proxy.rate_limit', value: 2 },
        { metric: 'prevented_halt', bucket: 'leaf=manager.continue', value: 1 },
        // A row persisted before the counter was keyed by leaf.
        { metric: 'prevented_halt', bucket: 'kind=anti_halting', value: 4 },
        { metric: 'tokens', bucket: 'input', value: 500 },
        { metric: 'tokens', bucket: 'output', value: 120 },
        { metric: 'model_requests', bucket: 'model=claude-opus', value: 3 },
        { metric: 'non_idle_ms', bucket: '', value: 20000 },
      ],
      samples: [
        { metric: 'agent_wait_ms', bucket: 'category=model', timestamp: 1, value: 1500 },
        { metric: 'cpu_time_us', bucket: 'command=agent', timestamp: 1, value: 4000 },
        { metric: 'io_bytes', bucket: 'command=agent', timestamp: 1, value: 2000 },
        { metric: 'turn_ms', bucket: '', timestamp: 1, value: 3000 },
        { metric: 'human_response_ms', bucket: '', timestamp: 1, value: 8000 },
        {
          metric: 'context_occupancy',
          bucket: 'role=implementation;project=proj-a',
          timestamp: 10,
          value: 0.4,
        },
      ],
      snapshotFootprint: {
        snapshotCount: 4,
        totalNominalBytes: 4096,
        totalReclaimableBytes: 1024,
        reclaimableReportable: true,
      },
    };

    const view = buildAnalyticsView(rollup);

    expect(view.scope).toBe('session');
    expect(view.preventedHalts.total).toBe(7);
    // Sorted by leaf key; the legacy row keeps its old kind label.
    expect(view.preventedHalts.byLeaf).toEqual([
      { label: 'anti_halting', value: 4 },
      { label: 'manager.continue', value: 1 },
      { label: 'proxy.rate_limit', value: 2 },
    ]);
    expect(view.tokens).toEqual({ input: 500, output: 120, cached: 0, total: 620 });
    expect(view.models).toEqual([{ label: 'claude-opus', value: 3 }]);
    expect(view.waitTime.totalMs).toBe(1500);
    expect(view.waitTime.byCategory).toEqual([{ label: 'model', value: 1500 }]);
    expect(view.cpuIo.totalCpuTimeUs).toBe(4000);
    expect(view.cpuIo.totalIoBytes).toBe(2000);
    expect(view.cpuIo.cpuToIoRatio).toBe(2);
    expect(view.activity.nonIdleMs).toBe(20000);
    expect(view.activity.avgTurnMs).toBe(3000);
    expect(view.humanResponse.avgResponseMs).toBe(8000);
    expect(view.snapshots.snapshotCount).toBe(4);
    expect(view.contextHeatmap.roles).toEqual(['implementation']);
    expect(view.contextHeatmap.cells).toHaveLength(1);
  });

  it('buckets the project-scope context heatmap by role and time', () => {
    // Rolled-up (project-tier) occupancy samples: two roles, several time buckets.
    const rollup: AnalyticsRollup = {
      scope: 'project',
      scopeId: 'proj-a',
      counters: [],
      samples: [
        {
          metric: 'context_occupancy',
          bucket: 'role=implementation;project=proj-a',
          timestamp: 10,
          value: 0.2,
        },
        {
          metric: 'context_occupancy',
          bucket: 'role=implementation;project=proj-a',
          timestamp: 40,
          value: 0.4,
        },
        {
          metric: 'context_occupancy',
          bucket: 'role=research;project=proj-a',
          timestamp: 10,
          value: 0.6,
        },
        {
          metric: 'context_occupancy',
          bucket: 'role=research;project=proj-a',
          timestamp: 350,
          value: 0.8,
        },
      ],
      snapshotFootprint: emptyFootprint,
    };

    const view = buildAnalyticsView(rollup, 300);

    expect(view.contextHeatmap.roles).toEqual(['implementation', 'research']);
    // implementation: ts 10 & 40 fold into one 300s bucket (mean 0.3).
    const impl = cellsForRole(view.contextHeatmap, 'implementation');
    expect(impl).toHaveLength(1);
    expect(impl[0]!.timeBucket).toBe(0);
    expect(impl[0]!.occupancy).toBeCloseTo(0.3, 9);
    expect(impl[0]!.sampleCount).toBe(2);
    // research: ts 10 (bucket 0) & 350 (bucket 300) → two buckets.
    const research = cellsForRole(view.contextHeatmap, 'research');
    expect(research.map(c => c.timeBucket)).toEqual([0, 300]);
  });

  it('reads global-scope summed counters', () => {
    const rollup: AnalyticsRollup = {
      scope: 'global',
      scopeId: '',
      counters: [{ metric: 'tokens', bucket: 'input', value: 350 }],
      samples: [],
      snapshotFootprint: emptyFootprint,
    };
    const view = buildAnalyticsView(rollup);
    expect(view.scope).toBe('global');
    expect(view.tokens.input).toBe(350);
  });

  it('names the halts by leaf from the served leaf table, in its order', () => {
    // The table `GET /api/v1/analytics/prevented-halt-leaves` serves, as the
    // Rust side recorded it (stand-ins/halts-popup.ts): no name is written here.
    const table = HALTS_POPUP_FIXTURE.leafTable;
    const nameOf = (key: string) => table.leaves.find(leaf => leaf.key === key)!.name;
    const rollup: AnalyticsRollup = {
      scope: 'session',
      scopeId: 's1',
      counters: [
        { metric: 'prevented_halt', bucket: 'leaf=safety.prompt', value: 1 },
        { metric: 'prevented_halt', bucket: 'leaf=proxy.rate_limit', value: 2 },
        { metric: 'prevented_halt', bucket: 'leaf=stall.deadlock', value: 3 },
        // A key this table does not hold, and a row persisted before the leaves.
        { metric: 'prevented_halt', bucket: 'leaf=proxy.not_in_this_build', value: 5 },
        { metric: 'prevented_halt', bucket: 'kind=anti_halting', value: 4 },
      ],
      samples: [],
      snapshotFootprint: emptyFootprint,
    };

    const view = buildAnalyticsView(rollup, undefined, table);

    expect(view.preventedHalts.total).toBe(15);
    // The table's leaves in its order, by name; the rest after, by key.
    expect(view.preventedHalts.byLeaf).toEqual([
      { label: nameOf('proxy.rate_limit'), value: 2 },
      { label: nameOf('stall.deadlock'), value: 3 },
      { label: nameOf('safety.prompt'), value: 1 },
      { label: 'anti_halting', value: 4 },
      { label: 'proxy.not_in_this_build', value: 5 },
    ]);
  });
});
