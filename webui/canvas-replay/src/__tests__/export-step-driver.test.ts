/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the `?exportMode=1` deterministic stepping bridge
 * (`webui/canvas-replay/src/export/step-driver.ts`, `ICSR-AREQ11`).
 */

import { describe, expect, it, vi } from 'vitest';

import { ChunkLoader } from '../data/chunk-loader';
import { Camera2D } from '../engine/camera';
import { CanvasReplayScene } from '../engine/scene';
import {
  computeFrameStateSha256,
  installExportStepBridge,
  isExportModeSearch,
  prepareExportStepBridge,
  type ReplayExportWindow,
} from '../export/step-driver';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import { ChoreographyEngine } from '../playback/choreography';
import type { SceneRenderFrame, SceneRenderer } from '../render/canvas2d-renderer';

function createDeterministicMockRenderer(
  width = 64,
  height = 36,
): {
  renderer: SceneRenderer;
  flushSpy: ReturnType<typeof vi.fn>;
  renderSpy: ReturnType<typeof vi.fn>;
  getLastFrame: () => SceneRenderFrame | null;
} {
  let lastFrame: SceneRenderFrame | null = null;
  const flushSpy = vi.fn();
  const renderSpy = vi.fn((frame: SceneRenderFrame) => {
    lastFrame = frame;
  });

  const renderer: SceneRenderer = {
    backend: 'webgl2',
    resize: vi.fn(),
    render: renderSpy,
    flush: flushSpy,
    readRgbaPixels: () => {
      if (!lastFrame) return null;
      // Deterministically synthesize RGBA bytes from camera + frame timestamp + visible count
      const buf = new Uint8Array(width * height * 4);
      const seedA = Math.round(lastFrame.globalTimeMs) & 0xff;
      const seedB = Math.round(lastFrame.camera.zoom * 100) & 0xff;
      const seedC = lastFrame.visiblePanes.length & 0xff;
      for (let i = 0; i < buf.length; i += 4) {
        buf[i] = (seedA + (i >> 2)) & 0xff;
        buf[i + 1] = seedB;
        buf[i + 2] = seedC;
        buf[i + 3] = 255;
      }
      return buf;
    },
    dispose: vi.fn(),
  };

  return {
    renderer,
    flushSpy,
    renderSpy,
    getLastFrame: () => lastFrame,
  };
}

describe('isExportModeSearch', () => {
  it('detects ?exportMode=1 and ?exportMode=true cleanly', () => {
    expect(isExportModeSearch('?exportMode=1')).toBe(true);
    expect(isExportModeSearch('?manifest=/m.json&exportMode=1&renderer=webgl2')).toBe(true);
    expect(isExportModeSearch('?exportMode=true')).toBe(true);
    expect(isExportModeSearch('?exportMode=0')).toBe(false);
    expect(isExportModeSearch('?manifest=/m.json')).toBe(false);
    expect(isExportModeSearch('')).toBe(false);
  });
});

describe('Deterministic export step bridge with ChoreographyEngine', () => {
  it('steps choreography time-warp, camera flights, captions, gl.finish(), and yields 100% identical SHA-256 digests across runs', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 1234,
      sessionCount: 6,
      durationMs: 24000,
      buildAhrc: true,
    });
    const loader = await ChunkLoader.fromMemoryAhrc(fixture.ahrcBytes!);
    const firstSessionId = loader.manifest.sessions[0]!.session_id;
    const startMs = loader.manifest.time_range.start_ms;

    const choreography = ChoreographyEngine.parse(
      {
        schema_version: 1,
        title: 'Deterministic M4 Unit Cut',
        duration_s: 2.0,
        fps: 60,
        initial_layout: 'milestone_cluster',
        ended_mode: 'tombstone',
        linger_presentation_s: 1.5,
        start_replay_ms: startMs,
        time_warp: [
          { at_s: 0.0, speed: 4.0, ease: 'linear' },
          { at_s: 1.0, speed: 1.0, ease: 'ease_in_out_cubic' },
          { at_s: 2.0, speed: 8.0, ease: 'ease_in_out_expo' },
        ],
        camera: [
          { at_s: 0.0, target: { kind: 'fit_all', padding: 100 }, ease: 'linear' },
          {
            at_s: 1.2,
            target: { kind: 'focus_session', session_id: firstSessionId, zoom: 1.4 },
            spotlight_dim: 0.25,
            ease: 'ease_in_out_cubic',
          },
        ],
        captions: [
          {
            start_s: 0.2,
            end_s: 1.6,
            badge: 'M4',
            title: 'Deterministic Export Test',
            subtitle: 'Zero drift across runs',
          },
        ],
      },
      { manifest: loader.manifest },
    );

    const mockA = createDeterministicMockRenderer();
    const cameraA = new Camera2D({}, { width: 1920, height: 1080, dpr: 1 });
    const sceneA = new CanvasReplayScene(loader, { camera: cameraA, renderer: mockA.renderer });
    const winA: ReplayExportWindow = {};

    const steppedCaptionCounts: number[] = [];
    const uninstallA = await prepareExportStepBridge(sceneA, {
      target: winA,
      choreography,
      renderer: mockA.renderer,
      hashPixels: true,
      warmUpFrame: true,
      onFrameStepped: detail => {
        steppedCaptionCounts.push(detail.directive?.activeCaptions.length ?? 0);
      },
    });

    expect(winA.__AH_REPLAY_READY__).toBe(true);
    expect(winA.__AH_REPLAY_INFO__?.backend).toBe('webgl2');
    expect(winA.__AH_REPLAY_INFO__?.hasChoreography).toBe(true);
    expect(winA.__AH_REPLAY_INFO__?.fps).toBe(60);
    expect(winA.__AH_REPLAY_INFO__?.durationS).toBe(2.0);
    // Warmup frame invoked flush() once before ready
    expect(mockA.flushSpy).toHaveBeenCalledTimes(1);

    const sampleIndices = [0, 15, 30, 60, 90, 119];
    const runA = [];
    for (const idx of sampleIndices) {
      const res = await winA.__AH_REPLAY_STEP__!(idx, idx / 60);
      expect(res.frameSha256).toHaveLength(64);
      expect(res.stateSha256).toHaveLength(64);
      expect(res.rgbaByteLength).toBe(64 * 36 * 4);
      runA.push(res);
    }

    // Flush called 1 warmup + 6 stepped frames
    expect(mockA.flushSpy).toHaveBeenCalledTimes(1 + sampleIndices.length);
    // Caption active at t=0.5s (idx 30) and t=1.0s (idx 60), inactive at t=0s (idx 0)
    expect(runA[0]!.activeCaptionCount).toBe(0);
    expect(runA[2]!.activeCaptionCount).toBe(1);
    // Spotlight dims non-focused panes by idx 90 (t=1.5s)
    expect(runA[4]!.spotlightDim).toBeCloseTo(0.25, 4);
    expect(runA[4]!.focusedSessionId).toBe(firstSessionId);
    expect(steppedCaptionCounts.length).toBe(1 + sampleIndices.length);

    // Second independent scene & bridge stepping in reverse order must yield bit-identical hashes
    const mockB = createDeterministicMockRenderer();
    const cameraB = new Camera2D({}, { width: 1920, height: 1080, dpr: 1 });
    const sceneB = new CanvasReplayScene(loader, { camera: cameraB, renderer: mockB.renderer });
    const winB: ReplayExportWindow = {};
    const uninstallB = await prepareExportStepBridge(sceneB, {
      target: winB,
      choreography,
      renderer: mockB.renderer,
      hashPixels: true,
      warmUpFrame: false,
    });

    const runBReversed = [];
    for (const idx of sampleIndices.slice().reverse()) {
      runBReversed.push(await winB.__AH_REPLAY_STEP__!(idx, idx / 60));
    }
    const runB = runBReversed.reverse();

    expect(runB.map(r => r.frameSha256)).toEqual(runA.map(r => r.frameSha256));
    expect(runB.map(r => r.stateSha256)).toEqual(runA.map(r => r.stateSha256));
    expect(runB.map(r => r.replayMs)).toEqual(runA.map(r => r.replayMs));

    uninstallA();
    uninstallB();
    expect(winA.__AH_REPLAY_READY__).toBe(false);
    expect(winA.__AH_REPLAY_STEP__).toBeUndefined();

    sceneA.dispose();
    sceneB.dispose();
    loader.dispose();
  });

  it('falls back to canonical state SHA-256 when hashPixels is false and cleans up cleanly', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 77,
      sessionCount: 3,
      durationMs: 10000,
      buildAhrc: false,
    });
    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const scene = new CanvasReplayScene(loader);
    const win: ReplayExportWindow = {};

    const uninstall = installExportStepBridge(scene, {
      target: win,
      timeMode: 'videoTimeS',
    });

    expect(win.__AH_REPLAY_READY__).toBe(true);
    const step = await win.__AH_REPLAY_STEP__!(5, 5 / 60);
    const lastFrame = scene.getLastFrame()!;
    const expectedStateHash = await computeFrameStateSha256(lastFrame);
    expect(step.frameSha256).toBe(expectedStateHash);
    expect(step.stateSha256).toBe(expectedStateHash);

    uninstall();
    expect(win.__AH_REPLAY_READY__).toBe(false);
    scene.dispose();
    loader.dispose();
  });
});
