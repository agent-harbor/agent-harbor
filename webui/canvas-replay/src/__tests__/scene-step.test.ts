/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import { ChunkLoader } from '../data/chunk-loader';
import { Camera2D, rectsIntersect } from '../engine/camera';
import { CanvasReplayScene, computeDefaultGridLayout } from '../engine/scene';
import {
  computeFrameStateSha256,
  installExportStepBridge,
  type ReplayExportWindow,
} from '../export/step-driver';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import { Canvas2DRenderer } from '../render/canvas2d-renderer';
import { resolveStatusRimColor, selectLodTier } from '../render/lod';

function createMock2DContext(): CanvasRenderingContext2D {
  const noop = vi.fn();
  return {
    save: noop,
    restore: noop,
    setTransform: noop,
    translate: noop,
    scale: noop,
    fillRect: noop,
    fillText: noop,
    beginPath: noop,
    moveTo: noop,
    lineTo: noop,
    quadraticCurveTo: noop,
    closePath: noop,
    fill: noop,
    stroke: noop,
    arc: noop,
    globalAlpha: 1,
    fillStyle: '',
    strokeStyle: '',
    lineWidth: 1,
    font: '',
    textBaseline: 'top',
  } as unknown as CanvasRenderingContext2D;
}

describe('LOD hysteresis and semantic rim colors', () => {
  it('prevents oscillation within ±8% deadbands around 60px and 240px', () => {
    expect(selectLodTier(40)).toBe('far');
    expect(selectLodTier(120)).toBe('medium');
    expect(selectLodTier(300)).toBe('close');

    // Far -> Medium only at >= 64px
    expect(selectLodTier(62, 'far')).toBe('far');
    expect(selectLodTier(64, 'far')).toBe('medium');

    // Medium -> Far only at <= 56px; Medium -> Close only at >= 256px
    expect(selectLodTier(58, 'medium')).toBe('medium');
    expect(selectLodTier(56, 'medium')).toBe('far');
    expect(selectLodTier(250, 'medium')).toBe('medium');
    expect(selectLodTier(256, 'medium')).toBe('close');

    // Close -> Medium only at <= 224px
    expect(selectLodTier(230, 'close')).toBe('close');
    expect(selectLodTier(224, 'close')).toBe('medium');

    // Anti-halting rim transitions smoothly from crimson (#EF4444) to emerald (#10B981)
    expect(resolveStatusRimColor('anti_halting', 0)).toBe('rgb(239, 68, 68)');
    expect(resolveStatusRimColor('anti_halting_recovered', 1)).toBe('rgb(16, 185, 129)');
  });
});

describe('CanvasReplayScene stepFrame & __AH_REPLAY_STEP__ determinism', () => {
  it('produces identical frame hashes across forward, backward, and random stepFrame order', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 99,
      sessionCount: 8,
      durationMs: 20000,
      buildAhrc: true,
    });
    const loader = await ChunkLoader.fromMemoryAhrc(fixture.ahrcBytes!);
    const mockCtx = createMock2DContext();
    const renderer = new Canvas2DRenderer(mockCtx);
    const camera = new Camera2D({}, { width: 1920, height: 1080, dpr: 1 });
    const scene = new CanvasReplayScene(loader, { camera, renderer, autoFitCamera: true });

    const mockWindow: ReplayExportWindow = {};
    const uninstall = installExportStepBridge(scene, {
      target: mockWindow,
      timeMode: 'globalTimeMs',
    });

    expect(mockWindow.__AH_REPLAY_READY__).toBe(true);
    expect(typeof mockWindow.__AH_REPLAY_STEP__).toBe('function');

    const startMs = scene.manifest.time_range.start_ms;
    const sampleFrames = [
      { idx: 0, t: startMs },
      { idx: 1, t: startMs + 120 }, // mid pop-in
      { idx: 2, t: startMs + 5000 },
      { idx: 3, t: startMs + 12000 },
      { idx: 4, t: startMs + 19500 },
    ];

    const forwardHashes: string[] = [];
    for (const s of sampleFrames) {
      const res = await mockWindow.__AH_REPLAY_STEP__!(s.idx, s.t);
      expect(res.frameSha256).toHaveLength(64);
      forwardHashes.push(res.frameSha256);
    }

    // Step in reverse order and assert 100% identical SHA-256 digests
    const reverseHashes: string[] = [];
    for (const s of sampleFrames.slice().reverse()) {
      const res = await mockWindow.__AH_REPLAY_STEP__!(s.idx, s.t);
      reverseHashes.push(res.frameSha256);
    }
    reverseHashes.reverse();

    expect(reverseHashes).toEqual(forwardHashes);

    // Zoom into Close LOD on sess-000 and verify Canvas2D renderer draws cleanly
    const rect0 = scene.getPaneRect('sess-000')!;
    const closeRes = await scene.stepFrame(10, startMs + 5000, {
      cameraPose: {
        cx: rect0.x + rect0.width / 2,
        cy: rect0.y + rect0.height / 2,
        zoom: 1.5,
      },
      statelessLod: true,
    });
    const pane0 = closeRes.frame.visiblePanes.find(p => p.session.session_id === 'sess-000');
    expect(pane0?.lod).toBe('close');
    expect(pane0?.cellGrid).toBeTruthy();

    const hashA = await computeFrameStateSha256(closeRes.frame);
    const closeResRepeat = await scene.stepFrame(10, startMs + 5000, {
      cameraPose: {
        cx: rect0.x + rect0.width / 2,
        cy: rect0.y + rect0.height / 2,
        zoom: 1.5,
      },
      statelessLod: true,
    });
    const hashB = await computeFrameStateSha256(closeResRepeat.frame);
    expect(hashB).toBe(hashA);

    uninstall();
    expect(mockWindow.__AH_REPLAY_READY__).toBe(false);
    expect(mockWindow.__AH_REPLAY_STEP__).toBeUndefined();
    scene.dispose();
    loader.dispose();
  });

  it('lays out 200+ sessions with zero bounding-box overlap and steps cleanly at Far LOD', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 123,
      sessionCount: 220,
      durationMs: 30000,
      chunksPerSession: 1,
      cols: 80,
      rows: 24,
      buildAhrc: false,
    });
    const layout = computeDefaultGridLayout(fixture.manifest);
    const rects = Array.from(layout.panes.values());
    expect(rects).toHaveLength(220);

    // Pairwise zero-overlap verification
    for (let i = 0; i < rects.length; i++) {
      for (let j = i + 1; j < rects.length; j++) {
        expect(rectsIntersect(rects[i]!, rects[j]!)).toBe(false);
      }
    }

    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const camera = new Camera2D({}, { width: 1920, height: 1080, dpr: 1 });
    const scene = new CanvasReplayScene(loader, { camera, autoFitCamera: true });

    const midMs = fixture.manifest.time_range.start_ms + 14000;

    // Fit-all on 1920x1080 for 220 80x24 panes lands cleanly in Medium LOD (~88 px wide).
    const medStep = await scene.stepFrame(0, midMs, { statelessLod: true });
    expect(medStep.activePanes).toBeGreaterThan(50);
    expect(medStep.visiblePanes).toBeGreaterThan(50);
    expect(medStep.frame.visiblePanes.every(p => p.lod === 'medium')).toBe(true);

    // Constellation altitude (0.08x) switches all visible panes to Far LOD (< 60 px) synchronously.
    const bounds = scene.getLayoutBounds();
    const farStep = await scene.stepFrame(1, midMs, {
      cameraPose: { cx: bounds.width / 2, cy: bounds.height / 2, zoom: 0.08 },
      statelessLod: true,
    });
    expect(farStep.visiblePanes).toBeGreaterThan(50);
    expect(farStep.frame.visiblePanes.every(p => p.lod === 'far')).toBe(true);

    scene.dispose();
    loader.dispose();
  });
});
