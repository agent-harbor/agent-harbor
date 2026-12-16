/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  GlobalTimelineClock,
  MAX_CONTINUOUS_SPEED,
  MIN_CONTINUOUS_SPEED,
  SPEED_PRESETS,
  advanceGlobalTime,
  logSliderToSpeed,
  normalizeDeadAirSpans,
  speedToLogSlider,
} from '../playback/clock';

describe('GlobalTimelineClock & variable speed / dead-air acceleration', () => {
  it('steps cleanly across all preset speeds (0.25x..300x) and clamps at boundaries', () => {
    const clock = new GlobalTimelineClock({ startMs: 1000, endMs: 100_000, initialSpeed: 1 });
    expect(SPEED_PRESETS).toEqual([0.25, 1, 5, 25, 100, 300]);

    expect(clock.stepSpeedDown()).toBe(0.25);
    expect(clock.stepSpeedDown()).toBe(0.25); // clamped at min preset

    const upward: number[] = [];
    for (let i = 0; i < 7; i++) {
      upward.push(clock.stepSpeedUp());
    }
    expect(upward).toEqual([1, 5, 25, 100, 300, 300, 300]);

    // From an intermediate continuous speed (e.g. 12x), step up -> 25x, step down -> 5x.
    clock.setSpeed(12);
    expect(clock.stepSpeedUp()).toBe(25);
    clock.setSpeed(12);
    expect(clock.stepSpeedDown()).toBe(5);
  });

  it('bijectively maps continuous speeds [0.1x..500x] through the logarithmic slider', () => {
    const testSpeeds = [MIN_CONTINUOUS_SPEED, 0.25, 1, 5, 25, 100, 300, MAX_CONTINUOUS_SPEED];
    for (const s of testSpeeds) {
      const pos = speedToLogSlider(s);
      expect(pos).toBeGreaterThanOrEqual(0);
      expect(pos).toBeLessThanOrEqual(1);
      const back = logSliderToSpeed(pos);
      expect(back).toBeCloseTo(s, 10);
    }

    const clock = new GlobalTimelineClock({ startMs: 0, endMs: 10_000 });
    clock.setSpeedFromLogSlider(0.5);
    const expectedGeoMean = Math.sqrt(MIN_CONTINUOUS_SPEED * MAX_CONTINUOUS_SPEED);
    expect(clock.getSpeed()).toBeCloseTo(expectedGeoMean, 9);
    expect(clock.getSpeedLogSlider()).toBeCloseTo(0.5, 9);
  });

  it('accelerates through dead-air spans with exact boundary splitting and zero overshoot', () => {
    // Timeline: [0, 100_000], dead-air quiet span [10_000, 30_000] at 200x.
    const spans = [{ start_ms: 10_000, end_ms: 30_000, suggested_speed: 200 }];
    const clock = new GlobalTimelineClock({
      startMs: 0,
      endMs: 100_000,
      initialTimeMs: 9_950,
      initialSpeed: 1,
      playing: true,
      compressDeadAir: true,
      deadAirSpans: spans,
    });

    // At t = 9_950 (50 ms before dead-air):
    //   - 50 ms frame time reaches 10_000 at 1x
    //   - 20_000 / 200 = 100 ms frame time traverses the entire 20s dead-air span [10_000, 30_000]
    //   - remaining 50 ms frame time advances at 1x to 30_050!
    const snap = clock.tick(200);
    expect(snap.globalTimeMs).toBeCloseTo(30_050, 9);
    expect(snap.inDeadAir).toBe(false);
    expect(snap.effectiveSpeed).toBe(1);

    // Inside dead-air span: effective speed reflects suggested_speed when userSpeed < suggested_speed.
    clock.seek(15_000);
    expect(clock.getSnapshot().inDeadAir).toBe(true);
    expect(clock.getEffectiveSpeed()).toBe(200);

    // If user is already faster (300x > 200x), never slow down inside dead air.
    clock.setSpeed(300);
    expect(clock.getEffectiveSpeed()).toBe(300);

    // When compressDeadAir is toggled off, original wall-clock speed (1x) is preserved faithfully.
    clock.setSpeed(1);
    clock.setCompressDeadAir(false);
    expect(clock.getEffectiveSpeed()).toBe(1);
    clock.tick(100);
    expect(clock.getTimeMs()).toBeCloseTo(15_100, 9);
  });

  it('normalizes overlapping dead-air spans and handles clamping vs looping', () => {
    const merged = normalizeDeadAirSpans(
      [
        { start_ms: 5000, end_ms: 15000, suggested_speed: 100 },
        { start_ms: 12000, end_ms: 20000, suggested_speed: 250 },
        { start_ms: -500, end_ms: 1000, suggested_speed: 50 },
      ],
      0,
      30_000,
    );
    expect(merged).toEqual([
      { start_ms: 0, end_ms: 1000, suggested_speed: 50 },
      { start_ms: 5000, end_ms: 20000, suggested_speed: 250 },
    ]);

    // Non-looping clamps at endMs and auto-pauses.
    const nonLoop = new GlobalTimelineClock({
      startMs: 1000,
      endMs: 2000,
      initialTimeMs: 1900,
      initialSpeed: 5,
      playing: true,
      loop: false,
    });
    const endSnap = nonLoop.tick(100);
    expect(endSnap.globalTimeMs).toBe(2000);
    expect(endSnap.playing).toBe(false);
    expect(endSnap.atEnd).toBe(true);

    // Looping wraps seamlessly around durationMs.
    const looped = advanceGlobalTime({
      currentMs: 1900,
      frameDtMs: 50,
      userSpeed: 5,
      startMs: 1000,
      endMs: 2000,
      loop: true,
      compressDeadAir: false,
      deadAirSpans: [],
    });
    expect(looped.looped).toBe(true);
    expect(looped.globalTimeMs).toBeCloseTo(1150, 9);
  });

  it('supports frame-quantum stepping and semantic event stepping', () => {
    const clock = new GlobalTimelineClock({
      startMs: 1000,
      endMs: 5000,
      initialTimeMs: 2000,
      playing: true,
      frameQuantumMs: 16,
      eventTimestampsMs: [1500, 2200, 3800],
    });

    // Frame step pauses playback and shifts by exact quantum.
    expect(clock.stepFrameForward()).toBe(2016);
    expect(clock.isPlaying()).toBe(false);
    expect(clock.stepFrameBackward()).toBe(2000);

    // Event stepping jumps strictly forward/backward through sorted timestamps.
    expect(clock.stepEventForward()).toBe(2200);
    expect(clock.stepEventForward()).toBe(3800);
    expect(clock.stepEventForward()).toBeNull();
    expect(clock.stepEventBackward()).toBe(2200);
    expect(clock.stepEventBackward()).toBe(1500);
    expect(clock.stepEventBackward()).toBeNull();
  });
});
