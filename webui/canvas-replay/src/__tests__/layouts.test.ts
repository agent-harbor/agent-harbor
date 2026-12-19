/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M2 Spatial Layout verification (`ICSR-AREQ6`, §5.3):
 *   - All 4 deterministic layouts (`milestone_cluster`, `host_grid`,
 *     `hierarchy_tree`, `timeline_spiral`) verified for zero pairwise
 *     bounding-box overlap across 250 synthetic sessions
 *   - Determinism under repeated runs and shuffled session order
 *   - Milestone cluster halos & bounds enclosure
 *   - Host grid swimlane vs 2D tiled (> 8 hosts) modes
 *   - Hierarchy tree smooth cubic Bézier spawn edges & cycle safety
 *   - Timeline spiral chronological outward growth & radial time rings
 */

import { describe, expect, it } from 'vitest';

import type { ReplayManifest, SessionEntry } from '../codec/manifest';
import { ChunkLoader } from '../data/chunk-loader';
import { Camera2D, rectsIntersect } from '../engine/camera';
import { CanvasReplayScene } from '../engine/scene';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import {
  ALL_LAYOUT_MODES,
  computeHierarchyTreeLayout,
  computeHostGridLayout,
  computeMilestoneClusterLayout,
  computeSpatialLayout,
  computeTimelineSpiralLayout,
  evaluateCubicBezier,
  evaluateCubicBezierTangent,
  sampleCubicBezier,
  verifyNoOverlaps,
  type LayoutMode,
} from '../layout/index';

function makeHeterogeneous250SessionManifest(baseManifest: ReplayManifest): ReplayManifest {
  const dimVariants: ReadonlyArray<readonly [number, number]> = [
    [80, 24],
    [120, 36],
    [100, 30],
    [140, 40],
  ];
  const sessions: SessionEntry[] = baseManifest.sessions.map((s, idx) => {
    const [cols, rows] = dimVariants[idx % dimVariants.length]!;
    return {
      ...s,
      initial_cols: cols,
      initial_rows: rows,
    };
  });
  return {
    ...baseManifest,
    sessions,
  };
}

function assertBruteForceZeroOverlap(
  panes: ReadonlyMap<
    string,
    { sessionId: string; x: number; y: number; width: number; height: number }
  >,
): void {
  const list = Array.from(panes.values());
  for (let i = 0; i < list.length; i++) {
    const a = list[i]!;
    for (let j = i + 1; j < list.length; j++) {
      const b = list[j]!;
      if (rectsIntersect(a, b)) {
        throw new Error(
          `Overlap detected between ${a.sessionId} (${a.x},${a.y},${a.width}x${a.height}) and ${b.sessionId} (${b.x},${b.y},${b.width}x${b.height})`,
        );
      }
    }
  }
}

describe('test_all_four_layouts_zero_overlap_250_sessions', () => {
  it('produces zero pairwise bounding-box overlaps and identical coordinates across all 4 layouts on 250 heterogeneous sessions', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 2026,
      sessionCount: 250,
      durationMs: 120000,
      chunksPerSession: 1,
      cols: 80,
      rows: 24,
      buildAhrc: false,
    });

    const manifest = makeHeterogeneous250SessionManifest(fixture.manifest);
    // Shuffled copy of manifest.sessions to assert order-independent determinism.
    const shuffledManifest: ReplayManifest = {
      ...manifest,
      sessions: manifest.sessions.slice().reverse(),
    };

    for (const mode of ALL_LAYOUT_MODES) {
      const resA = computeSpatialLayout(manifest, mode);
      const resB = computeSpatialLayout(manifest, mode);
      const resShuffled = computeSpatialLayout(shuffledManifest, mode);

      expect(resA.mode).toBe(mode);
      expect(resA.panes.size).toBe(250);
      expect(resA.bounds.width).toBeGreaterThan(0);
      expect(resA.bounds.height).toBeGreaterThan(0);

      // Sweep-line O(N log N) overlap check + brute-force O(N^2) cross-check
      const sweep = verifyNoOverlaps(resA.panes);
      expect(sweep.valid, `sweep-line found overlaps in ${mode}`).toBe(true);
      expect(sweep.overlaps).toHaveLength(0);
      assertBruteForceZeroOverlap(resA.panes);

      // Exact determinism across repeated runs and shuffled session ordering
      for (const [id, paneA] of resA.panes) {
        const paneB = resB.panes.get(id);
        const paneS = resShuffled.panes.get(id);
        expect(paneB).toEqual(paneA);
        expect(paneS).toEqual(paneA);
      }
      expect(resB.bounds).toEqual(resA.bounds);
      expect(resShuffled.bounds).toEqual(resA.bounds);
    }
  });

  it('detects injected overlaps via verifyNoOverlaps', () => {
    const check = verifyNoOverlaps([
      { sessionId: 'a', x: 0, y: 0, width: 100, height: 100 },
      { sessionId: 'b', x: 100, y: 0, width: 100, height: 100 }, // touching edge only -> ok
      { sessionId: 'c', x: 50, y: 50, width: 100, height: 100 }, // overlaps a and b
    ]);
    expect(check.valid).toBe(false);
    expect(check.overlaps).toEqual([
      { a: 'a', b: 'c' },
      { a: 'b', b: 'c' },
    ]);
  });
});

describe('Individual spatial layout invariants', () => {
  it('milestone_cluster encloses every session inside its non-overlapping milestone halo with labels', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 77,
      sessionCount: 45,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const res = computeMilestoneClusterLayout(fixture.manifest, { clusterMargin: 180 });

    expect(res.clusters).toHaveLength(fixture.manifest.milestones.length);
    for (const halo of res.clusters) {
      expect(halo.kind).toBe('milestone');
      expect(halo.label).toContain(halo.id);
      expect(halo.color).toMatch(/^#[0-9A-Fa-f]{6}$/);
      expect(halo.sessionIds.length).toBeGreaterThan(0);

      for (const sid of halo.sessionIds) {
        const p = res.panes.get(sid)!;
        expect(p.clusterId).toBe(halo.id);
        expect(p.x).toBeGreaterThanOrEqual(halo.rect.x);
        expect(p.y).toBeGreaterThanOrEqual(halo.rect.y + halo.headerHeight);
        expect(p.x + p.width).toBeLessThanOrEqual(halo.rect.x + halo.rect.width);
        expect(p.y + p.height).toBeLessThanOrEqual(halo.rect.y + halo.rect.height);
      }
    }

    // Halos themselves must never overlap each other
    for (let i = 0; i < res.clusters.length; i++) {
      for (let j = i + 1; j < res.clusters.length; j++) {
        expect(rectsIntersect(res.clusters[i]!.rect, res.clusters[j]!.rect)).toBe(false);
      }
    }
  });

  it('host_grid supports both horizontal swimlanes (<= 8 hosts) and 2D tiled host grid (> 8 hosts)', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 88,
      sessionCount: 36,
      chunksPerSession: 1,
      buildAhrc: false,
    });

    // 3 hosts -> horizontal swimlanes stacked vertically (all x === 0)
    const swimlaneRes = computeHostGridLayout(fixture.manifest);
    expect(swimlaneRes.clusters).toHaveLength(3);
    expect(swimlaneRes.clusters.every(c => c.kind === 'host' && c.rect.x === 0)).toBe(true);
    expect(verifyNoOverlaps(swimlaneRes.panes).valid).toBe(true);

    // 12 hosts -> 2D tiled host grid
    const manyHosts = Array.from({ length: 12 }, (_, i) => ({
      id: `host-${String(i + 1).padStart(2, '0')}`,
      label: `worker-${i + 1}`,
      clock_skew_ms: i * 15,
    }));
    const manyHostManifest: ReplayManifest = {
      ...fixture.manifest,
      hosts: manyHosts,
      sessions: fixture.manifest.sessions.map((s, idx) => ({
        ...s,
        host: manyHosts[idx % manyHosts.length]!.id,
      })),
    };

    const tiledRes = computeHostGridLayout(manyHostManifest);
    expect(tiledRes.clusters).toHaveLength(12);
    // Tiled grid uses multiple columns (not all x === 0)
    expect(new Set(tiledRes.clusters.map(c => c.rect.x)).size).toBeGreaterThan(1);
    expect(verifyNoOverlaps(tiledRes.panes).valid).toBe(true);
    for (let i = 0; i < tiledRes.clusters.length; i++) {
      for (let j = i + 1; j < tiledRes.clusters.length; j++) {
        expect(rectsIntersect(tiledRes.clusters[i]!.rect, tiledRes.clusters[j]!.rect)).toBe(false);
      }
    }
  });

  it('hierarchy_tree wires smooth cubic Bézier spawn edges from parent bottom-center to child top-center and handles cycles safely', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 55,
      sessionCount: 30,
      chunksPerSession: 1,
      buildAhrc: false,
    });

    const treeRes = computeHierarchyTreeLayout(fixture.manifest);
    expect(treeRes.panes.size).toBe(30);
    expect(treeRes.edges.length).toBe(29); // 1 root (sess-000), 29 children
    expect(verifyNoOverlaps(treeRes.panes).valid).toBe(true);

    for (const edge of treeRes.edges) {
      const parent = treeRes.panes.get(edge.parentSessionId)!;
      const child = treeRes.panes.get(edge.childSessionId)!;
      expect(child.parentEdgeId).toBe(edge.id);

      // Exact endpoints: parent bottom-center -> child top-center
      expect(edge.p0.x).toBeCloseTo(parent.x + parent.width / 2, 5);
      expect(edge.p0.y).toBeCloseTo(parent.y + parent.height, 5);
      expect(edge.p3.x).toBeCloseTo(child.x + child.width / 2, 5);
      expect(edge.p3.y).toBeCloseTo(child.y, 5);
      expect(child.y).toBeGreaterThan(parent.y + parent.height);

      // Cubic Bézier evaluation matches endpoints & vertical entry/exit tangents
      expect(evaluateCubicBezier(edge, 0)).toEqual(edge.p0);
      expect(evaluateCubicBezier(edge, 1)).toEqual(edge.p3);
      const startTangent = evaluateCubicBezierTangent(edge, 0);
      const endTangent = evaluateCubicBezierTangent(edge, 1);
      expect(startTangent.x).toBeCloseTo(0, 5);
      expect(startTangent.y).toBeGreaterThan(0);
      expect(endTangent.x).toBeCloseTo(0, 5);
      expect(endTangent.y).toBeGreaterThan(0);

      const sampled = sampleCubicBezier(edge, 16);
      expect(sampled).toHaveLength(17);
      expect(sampled[0]).toEqual(edge.p0);
      expect(sampled[16]).toEqual(edge.p3);
    }

    // Cycle & self-parent & missing-parent resilience
    const cyclicSessions = fixture.manifest.sessions.slice(0, 4).map((s, idx) => ({
      ...s,
      parent_session_id:
        idx === 0
          ? 'sess-001' // cycle 0 <-> 1
          : idx === 1
            ? 'sess-000'
            : idx === 2
              ? 'sess-002' // self-loop
              : 'missing-parent-999', // orphan
    }));
    const cyclicRes = computeHierarchyTreeLayout({
      ...fixture.manifest,
      sessions: cyclicSessions,
    });
    expect(cyclicRes.panes.size).toBe(4);
    expect(verifyNoOverlaps(cyclicRes.panes).valid).toBe(true);
  });

  it('timeline_spiral packs chronologically outward from origin with radial time rings and gutter clearance', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 101,
      sessionCount: 60,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const res = computeTimelineSpiralLayout(fixture.manifest, { spiralGutter: 40 });

    expect(res.panes.size).toBe(60);
    expect(verifyNoOverlaps(res.panes).valid).toBe(true);
    expect(res.timeRings.length).toBeGreaterThanOrEqual(2);

    // First chronological session sits centered at the origin (0, 0).
    const first = res.panes.get('sess-000')!;
    expect(Math.abs(first.x + first.width / 2)).toBeLessThanOrEqual(1);
    expect(Math.abs(first.y + first.height / 2)).toBeLessThanOrEqual(1);

    // Average distance of final 10 sessions is strictly further from origin than first 10.
    const sortedIds = fixture.manifest.sessions
      .slice()
      .sort((a, b) => a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id))
      .map(s => s.session_id);
    const avgDist = (ids: string[]) =>
      ids.reduce((acc, id) => {
        const p = res.panes.get(id)!;
        return acc + Math.hypot(p.x + p.width / 2, p.y + p.height / 2);
      }, 0) / ids.length;

    expect(avgDist(sortedIds.slice(-10))).toBeGreaterThan(avgDist(sortedIds.slice(0, 10)));
  });

  it('integrates all 4 layout modes cleanly into CanvasReplayScene frames', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 33,
      sessionCount: 16,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const camera = new Camera2D({}, { width: 1920, height: 1080, dpr: 1 });
    const scene = new CanvasReplayScene(loader, {
      camera,
      layoutMode: 'milestone_cluster',
      autoFitCamera: true,
    });

    const midMs = fixture.manifest.time_range.start_ms + 20000;
    const expectations: Array<{
      mode: LayoutMode;
      expectClusters: boolean;
      expectEdges: boolean;
      expectRings: boolean;
    }> = [
      { mode: 'milestone_cluster', expectClusters: true, expectEdges: false, expectRings: false },
      { mode: 'host_grid', expectClusters: true, expectEdges: false, expectRings: false },
      { mode: 'hierarchy_tree', expectClusters: false, expectEdges: true, expectRings: false },
      { mode: 'timeline_spiral', expectClusters: false, expectEdges: false, expectRings: true },
    ];

    for (const item of expectations) {
      scene.setLayoutMode(item.mode);
      expect(scene.getLayoutMode()).toBe(item.mode);
      const step = await scene.stepFrame(0, midMs, { statelessLod: true });
      expect(step.frame.layoutMode).toBe(item.mode);
      expect((step.frame.clusters?.length ?? 0) > 0).toBe(item.expectClusters);
      expect((step.frame.edges?.length ?? 0) > 0).toBe(item.expectEdges);
      expect((step.frame.timeRings?.length ?? 0) > 0).toBe(item.expectRings);
    }

    scene.dispose();
    loader.dispose();
  });
});
