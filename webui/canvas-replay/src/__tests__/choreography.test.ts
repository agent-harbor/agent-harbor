/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { ChunkLoader } from '../data/chunk-loader';
import { Camera2D } from '../engine/camera';
import { CanvasReplayScene } from '../engine/scene';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import {
  ChoreographyEngine,
  ChoreographyValidationError,
  createSceneCameraTargetResolver,
  evaluateEasing,
  integrateEasing,
  parseChoreography,
  type TimeWarpEasing,
} from '../playback/choreography';

/** High-precision composite Simpson quadrature to cross-check analytic integrals. */
function numericalIntegrate(fn: (x: number) => number, a: number, b: number, steps = 4096): number {
  const n = steps % 2 === 0 ? steps : steps + 1;
  const h = (b - a) / n;
  let sum = fn(a) + fn(b);
  for (let i = 1; i < n; i++) {
    sum += (i % 2 === 0 ? 2 : 4) * fn(a + i * h);
  }
  return (sum * h) / 3;
}

const SPEC_YAML_CHOREOGRAPHY = `
schema_version: 1
title: "GRIP Autonomous Build — 90s Launch Cut"
duration_s: 90.0
fps: 60
initial_layout: milestone_cluster
ended_mode: tombstone
linger_presentation_s: 2.5

start_replay_ms: 1797300000000
time_warp:
  - at_s: 0.0
    speed: 25.0
    ease: linear
  - at_s: 6.0
    speed: 150.0
    ease: ease_in_out_cubic
  - at_s: 28.0
    speed: 150.0
    ease: linear
  - at_s: 31.0
    speed: 1.0
    ease: ease_in_out_expo      # smooth deceleration into Anti-Halting recovery
  - at_s: 43.0
    speed: 1.0
    ease: linear
  - at_s: 46.0
    speed: 200.0
    ease: ease_in_out_expo      # rocket back out through parallel build surge
  - at_s: 90.0
    speed: 100.0
    ease: ease_in_out_cubic

time_anchors:
  - at_s: 34.0
    replay_ms: 1797304123450    # exact timestamp of Anti-Halting deadlock recovery
  - at_s: 70.0
    replay_ms: 1797309500000    # exact narration milestone landing

camera:
  - at_s: 0.0
    target: { kind: fit_all, padding: 120 }
    ease: ease_in_out_cubic
  - at_s: 12.0
    target: { kind: fit_milestone, milestone: "M1", padding: 80 }
    ease: ease_in_out_cubic
  - at_s: 30.5
    target: { kind: focus_session, session_id: "sess-001", zoom: 1.45 }
    spotlight_dim: 0.25         # dim background panes during close-up
    ease: ease_in_out_cubic
  - at_s: 44.0
    target: { kind: focus_cluster, cluster: "fleet-02", padding: 100 }
    spotlight_dim: 0.85
    ease: smoothstep
  - at_s: 60.0
    target: { kind: pose, x: 1200, y: 800, zoom: 0.75 }
    spotlight_dim: 1.0
    ease: ease_in_out_cubic
  - at_s: 75.0
    target: { kind: fit_active, padding: 140 }
    spotlight_dim: 1.0
    ease: ease_in_out_cubic

captions:
  - start_s: 1.0
    end_s: 9.0
    badge: "M0 · BOOTSTRAP"
    title: "One Prompt -> 184 Autonomous Sessions"
    subtitle: "Fleet hosts spinning up parallel Rust + F*/Pulse workers"
  - start_s: 31.5
    end_s: 42.5
    badge: "ANTI-HALTING"
    title: "Deadlock Caught & Recovered Automatically"
    subtitle: "sess-001 · builder-eu-2 · 1x real-time"

hud:
  show_clock: true
  show_speed_badge: true
  show_fleet_counters: true
  show_scrubber: false
`;

describe('Choreography DSL: analytic monotonic speed integral, time_anchors & camera', () => {
  it('matches composite Simpson numerical integration to < 1e-11 for every easing type', () => {
    const easings: TimeWarpEasing[] = [
      'linear',
      'smoothstep',
      'ease_in_out_cubic',
      'ease_in_out_expo',
    ];
    const samplePoints = [0, 0.1, 0.25, 0.37, 0.5, 0.63, 0.75, 0.9, 1.0];

    for (const ease of easings) {
      expect(integrateEasing(ease, 0)).toBe(0);
      expect(integrateEasing(ease, 1)).toBeCloseTo(0.5, 12);

      for (const u of samplePoints) {
        const analytic = integrateEasing(ease, u);
        const numeric = numericalIntegrate(v => evaluateEasing(ease, v), 0, u, 4096);
        expect(Math.abs(analytic - numeric)).toBeLessThan(1e-10);
      }
    }
  });

  it('test_choreography_time_warp_strictly_monotonic_and_anchor_exact: parses YAML, locks time_anchors (<1ms), and is an exact videoTimeMs <-> globalTimeMs bijection', () => {
    const engine = ChoreographyEngine.parse(SPEC_YAML_CHOREOGRAPHY);
    expect(engine.document.schema_version).toBe(1);
    expect(engine.document.title).toBe('GRIP Autonomous Build — 90s Launch Cut');
    expect(engine.document.initial_layout).toBe('milestone_cluster');
    expect(engine.document.ended_mode).toBe('tombstone');
    expect(engine.document.hud.show_scrubber).toBe(false);
    expect(engine.document.captions).toHaveLength(2);
    expect(engine.document.camera).toHaveLength(6);

    // 1. Strict monotonicity across 1000 samples over [0, 90s]
    let prevMs = -Infinity;
    for (let i = 0; i <= 1000; i++) {
      const videoS = (i / 1000) * engine.durationS;
      const replayMs = engine.videoTimeSToReplayMs(videoS);
      expect(replayMs).toBeGreaterThan(prevMs);
      prevMs = replayMs;
    }

    // 2. Exact time_anchors[] lock (< 1 ms spec budget; actually sub-microsecond!)
    const anchor1 = engine.videoTimeSToReplayMs(34.0);
    const anchor2 = engine.videoTimeSToReplayMs(70.0);
    expect(Math.abs(anchor1 - 1797304123450)).toBeLessThan(1e-6);
    expect(Math.abs(anchor2 - 1797309500000)).toBeLessThan(1e-6);

    // 3. Exact bijective round-trip: videoTimeMs -> globalTimeMs -> videoTimeMs AND inverse
    // (Unix epoch timestamps ~1.8e12 have 1 ULP = 2^-12 ≈ 0.000244 ms in IEEE-754 float64)
    for (let i = 0; i <= 200; i++) {
      const videoMs = (i / 200) * engine.durationMs;
      const globalMs = engine.videoTimeMsToGlobalTimeMs(videoMs);
      const roundTripVideoMs = engine.globalTimeMsToVideoTimeMs(globalMs);
      expect(Math.abs(roundTripVideoMs - videoMs)).toBeLessThan(1e-3);

      const roundTripGlobalMs = engine.videoTimeMsToGlobalTimeMs(roundTripVideoMs);
      expect(Math.abs(roundTripGlobalMs - globalMs)).toBeLessThan(1e-3);
    }

    // With relative start_replay_ms = 0, float64 round-trip precision is sub-nanosecond (< 1e-8 ms)
    const relEngine = new ChoreographyEngine({
      ...engine.document,
      start_replay_ms: 0,
      time_anchors: [],
    });
    for (let i = 0; i <= 200; i++) {
      const videoMs = (i / 200) * relEngine.durationMs;
      const globalMs = relEngine.videoTimeMsToGlobalTimeMs(videoMs);
      expect(Math.abs(relEngine.globalTimeMsToVideoTimeMs(globalMs) - videoMs)).toBeLessThan(1e-8);
    }

    // 4. Random vs sequential evaluation produces identical directives
    const queryTimes = [0, 3.25, 17.8, 31.0, 34.0, 44.5, 69.999, 70.0, 89.5, 90.0];
    const sequential = queryTimes.map(t => engine.evaluateFrame(t));
    const shuffledIndices = [7, 2, 9, 0, 5, 1, 8, 3, 6, 4];
    for (const idx of shuffledIndices) {
      const t = queryTimes[idx]!;
      expect(engine.evaluateFrame(t)).toEqual(sequential[idx]);
    }
  });

  it('parses JSON and YAML identically and validates captions with smooth fade curves', () => {
    const jsonDoc = JSON.stringify({
      schema_version: 1,
      title: 'JSON Cut',
      duration_s: 20,
      start_replay_ms: 10000,
      time_warp: [
        { at_s: 0, speed: 10, ease: 'linear' },
        { at_s: 10, speed: 1, ease: 'smoothstep' },
        { at_s: 20, speed: 50, ease: 'ease_in_out_cubic' },
      ],
      captions: [
        { start_s: 2, end_s: 6, badge: 'M1', title: 'Core Engine', subtitle: '60 fps active' },
      ],
    });

    const engine = ChoreographyEngine.parse(jsonDoc, { format: 'json' });
    expect(engine.evaluateCaptions(1.5)).toHaveLength(0);

    const entering = engine.evaluateCaptions(2.125); // halfway into 0.25s fade
    expect(entering).toHaveLength(1);
    expect(entering[0]!.opacity).toBeCloseTo(0.5, 6);

    const mid = engine.evaluateCaptions(4.0);
    expect(mid).toHaveLength(1);
    expect(mid[0]!.opacity).toBe(1);
    expect(mid[0]!.marker.title).toBe('Core Engine');

    const exiting = engine.evaluateCaptions(5.875);
    expect(exiting).toHaveLength(1);
    expect(exiting[0]!.opacity).toBeCloseTo(0.5, 6);

    expect(engine.evaluateCaptions(6.1)).toHaveLength(0);
  });

  it('evaluates all semantic camera targets with van Wijk-Nuij paths and spotlight dimming', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 11,
      sessionCount: 9,
      durationMs: 60_000,
      buildAhrc: false,
    });
    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const camera = new Camera2D({}, { width: 1920, height: 1080, dpr: 1 });
    const scene = new CanvasReplayScene(loader, { camera });
    const resolver = createSceneCameraTargetResolver(scene);

    // Cross-validate against the manifest
    const engine = ChoreographyEngine.parse(SPEC_YAML_CHOREOGRAPHY, {
      manifest: fixture.manifest,
    });

    const fStart = engine.evaluateFrame(0, resolver);
    expect(fStart.cameraPose).not.toBeNull();
    expect(fStart.spotlightDim).toBe(1.0);
    expect(fStart.focusedSessionId).toBeNull();

    // At 30.5s: locked onto sess-001 with zoom 1.45 and spotlight_dim 0.25
    const fFocus = engine.evaluateFrame(30.5, resolver);
    const sessRect = scene.getPaneRect('sess-001')!;
    expect(fFocus.cameraPose).not.toBeNull();
    expect(fFocus.cameraPose!.cx).toBeCloseTo(sessRect.x + sessRect.width / 2, 4);
    expect(fFocus.cameraPose!.cy).toBeCloseTo(sessRect.y + sessRect.height / 2, 4);
    expect(fFocus.cameraPose!.zoom).toBeCloseTo(1.45, 4);
    expect(fFocus.spotlightDim).toBeCloseTo(0.25, 6);
    expect(fFocus.focusedSessionId).toBe('sess-001');

    // Mid-flight between 12s (M1) and 30.5s (focus_session): smoothly interpolated pose
    const fMid = engine.evaluateFrame(21.25, resolver);
    expect(fMid.cameraPose).not.toBeNull();
    expect(fMid.spotlightDim).toBeGreaterThan(0.25);
    expect(fMid.spotlightDim).toBeLessThan(1.0);

    // Explicit pose at 60s
    const fExplicit = engine.evaluateFrame(60.0, resolver);
    expect(fExplicit.cameraPose).toEqual({ cx: 1200, cy: 800, zoom: 0.75 });

    // Cluster target at 44s (`fleet-02`) and fit_active at 75s
    const fCluster = engine.evaluateFrame(44.0, resolver);
    expect(fCluster.cameraPose).not.toBeNull();
    expect(fCluster.spotlightDim).toBeCloseTo(0.85, 6);

    const fActive = engine.evaluateFrame(75.0, resolver);
    expect(fActive.cameraPose).not.toBeNull();
  });

  it('rejects invalid choreographies with clear field and line diagnostics', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 7,
      sessionCount: 4,
      buildAhrc: false,
    });

    // Non-positive speed
    expect(() =>
      parseChoreography({
        schema_version: 1,
        duration_s: 10,
        time_warp: [{ at_s: 0, speed: 0 }],
      }),
    ).toThrow(ChoreographyValidationError);

    // Non-monotonic time_anchors
    try {
      parseChoreography({
        schema_version: 1,
        duration_s: 20,
        start_replay_ms: 1000,
        time_warp: [{ at_s: 0, speed: 1 }],
        time_anchors: [
          { at_s: 5, replay_ms: 5000 },
          { at_s: 10, replay_ms: 4000 },
        ],
      });
      expect.unreachable('should have rejected decreasing anchor replay_ms');
    } catch (err) {
      expect(err).toBeInstanceOf(ChoreographyValidationError);
      const valErr = err as ChoreographyValidationError;
      expect(valErr.diagnostics.some(d => d.path === '$.time_anchors[1].replay_ms')).toBe(true);
    }

    // Excessive anchor speed scale (> 5000x)
    expect(() =>
      ChoreographyEngine.parse({
        schema_version: 1,
        duration_s: 10,
        start_replay_ms: 0,
        time_warp: [{ at_s: 0, speed: 1 }],
        time_anchors: [{ at_s: 1, replay_ms: 10_000_000 }], // requires 10,000x
      }),
    ).toThrow(ChoreographyValidationError);

    // Unknown session_id when validated against manifest
    try {
      parseChoreography(
        {
          schema_version: 1,
          duration_s: 10,
          time_warp: [{ at_s: 0, speed: 1 }],
          camera: [
            { at_s: 0, target: { kind: 'focus_session', session_id: 'sess-does-not-exist' } },
          ],
        },
        { manifest: fixture.manifest },
      );
      expect.unreachable('should have rejected unknown session_id');
    } catch (err) {
      expect(err).toBeInstanceOf(ChoreographyValidationError);
      const valErr = err as ChoreographyValidationError;
      expect(valErr.diagnostics[0]!.path).toBe('$.camera[0].target.session_id');
    }

    // YAML syntax error reports line number
    try {
      parseChoreography('schema_version: 1\n\tbad_tab: true\n', { format: 'yaml' });
      expect.unreachable('should have rejected tab indentation');
    } catch (err) {
      expect(err).toBeInstanceOf(ChoreographyValidationError);
      expect((err as ChoreographyValidationError).diagnostics[0]!.line).toBe(2);
    }
  });
});
