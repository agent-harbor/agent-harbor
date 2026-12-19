/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  CAMERA_MAX_ZOOM,
  CAMERA_MIN_ZOOM,
  Camera2D,
  SpatialGridIndex,
  computePaneWorldSize,
  computeVanWijkNuijPath,
  evaluateVanWijkNuijPath,
  rectsIntersect,
  type PositionedPane,
} from '../engine/camera';

describe('Camera2D pan, zoom-to-pointer, bounds, and inertia', () => {
  it('preserves the exact world point under cursor across zoom steps and clamps to [0.05, 4.0]', () => {
    const cam = new Camera2D(
      { cx: 300, cy: -150, zoom: 1.0 },
      { width: 1920, height: 1080, dpr: 2 },
    );
    const pointerX = 1420;
    const pointerY = 310;
    const anchorBefore = cam.screenToWorld(pointerX, pointerY);

    for (const targetZoom of [2.5, 0.25, 3.8, 0.08, 1.33]) {
      cam.zoomToPoint(targetZoom, pointerX, pointerY);
      const anchorAfter = cam.screenToWorld(pointerX, pointerY);
      expect(anchorAfter.x).toBeCloseTo(anchorBefore.x, 8);
      expect(anchorAfter.y).toBeCloseTo(anchorBefore.y, 8);
    }

    cam.zoomToPoint(0.001, pointerX, pointerY);
    expect(cam.zoom).toBe(CAMERA_MIN_ZOOM);

    cam.zoomToPoint(99.0, pointerX, pointerY);
    expect(cam.zoom).toBe(CAMERA_MAX_ZOOM);

    // Round-trip worldToScreen <-> screenToWorld
    const pt = { x: 1234.5, y: -678.25 };
    const screen = cam.worldToScreen(pt.x, pt.y);
    const back = cam.screenToWorld(screen.x, screen.y);
    expect(back.x).toBeCloseTo(pt.x, 9);
    expect(back.y).toBeCloseTo(pt.y, 9);
  });

  it('computes canonical 120x36 pane world dimensions and damped inertial pan', () => {
    const sz = computePaneWorldSize(120, 36);
    expect(sz.width).toBe(720);
    expect(sz.bodyHeight).toBe(480);
    expect(sz.headerHeight).toBe(28);
    expect(sz.height).toBe(508);

    const cam = new Camera2D({ cx: 0, cy: 0, zoom: 1.0 });
    cam.setScreenPanVelocity(800, -400);
    let active = true;
    for (let i = 0; i < 120 && active; i++) {
      active = cam.stepInertia(1 / 60);
    }
    expect(cam.cx).toBeLessThan(0);
    expect(cam.cy).toBeGreaterThan(0);
    expect(Math.hypot(cam.velocityX, cam.velocityY)).toBeLessThan(1e-1);
  });
});

describe('van Wijk & Nuij smooth zoom-pan flight', () => {
  it('matches exact endpoints and zooms out during long lateral pans before diving in', () => {
    const from = { cx: 0, cy: 0, zoom: 1.5 };
    const to = { cx: 12000, cy: 4000, zoom: 1.5 };
    const path = computeVanWijkNuijPath(from, to, 1920);

    expect(path.isPureZoom).toBe(false);
    expect(path.totalLength).toBeGreaterThan(0);

    const p0 = evaluateVanWijkNuijPath(path, 0);
    expect(p0).toEqual(from);

    const p1 = evaluateVanWijkNuijPath(path, 1);
    expect(p1).toEqual(to);

    // Midpoint on a long lateral pan must zoom out significantly below 1.5x to retain spatial context.
    const mid = evaluateVanWijkNuijPath(path, 0.5);
    expect(mid.zoom).toBeLessThan(0.5);
    expect(mid.cx).toBeCloseTo(6000, 1);
    expect(mid.cy).toBeCloseTo(2000, 1);

    // Camera2D.flyTo + stepFlight drives the camera cleanly to exact target.
    const cam = new Camera2D(from, { width: 1920, height: 1080 });
    cam.flyTo(to, 1000, { durationMs: 2000 });
    expect(cam.isFlying()).toBe(true);
    cam.stepFlight(2000);
    expect(cam.zoom).toBeLessThan(0.5);
    cam.stepFlight(3000);
    expect(cam.isFlying()).toBe(false);
    expect(cam.getPose()).toEqual(to);
  });

  it('handles pure zoom (identical center) cleanly without NaN', () => {
    const from = { cx: 500, cy: -200, zoom: 0.2 };
    const to = { cx: 500, cy: -200, zoom: 2.0 };
    const path = computeVanWijkNuijPath(from, to, 1280);
    expect(path.isPureZoom).toBe(true);

    const mid = evaluateVanWijkNuijPath(path, 0.5);
    expect(mid.cx).toBe(500);
    expect(mid.cy).toBe(-200);
    // Geometric mean of 0.2 and 2.0 = sqrt(0.4) ≈ 0.6324555
    expect(mid.zoom).toBeCloseTo(Math.sqrt(0.2 * 2.0), 5);
  });
});

describe('SpatialGridIndex & viewport frustum culling', () => {
  it('returns the exact visible subset matching brute-force AABB intersection across 250 panes', () => {
    const panes: PositionedPane[] = [];
    for (let i = 0; i < 250; i++) {
      const col = i % 20;
      const row = Math.floor(i / 20);
      panes.push({
        sessionId: `sess-${i}`,
        x: col * 800,
        y: row * 560,
        width: 720,
        height: 508,
      });
    }

    const index = new SpatialGridIndex<PositionedPane>(1024);
    index.rebuild(panes);

    const cam = new Camera2D(
      { cx: 4200, cy: 2300, zoom: 0.45 },
      { width: 1920, height: 1080, dpr: 2 },
    );
    const frustum = cam.getVisibleWorldBounds();
    const culled = cam.cullVisiblePanes(index);
    const bruteForceIds = panes
      .filter(p => rectsIntersect(p, frustum))
      .map(p => p.sessionId)
      .sort();
    const culledIds = culled.map(c => c.pane.sessionId).sort();

    expect(culledIds).toEqual(bruteForceIds);
    expect(culled.length).toBeGreaterThan(0);
    expect(culled.length).toBeLessThan(250);
    expect(culled[0]!.projectedWidthPx).toBeCloseTo(720 * 0.45 * 2, 6);

    // Hit-test inside a specific pane
    const hit = index.hitTest(800 + 100, 560 + 100);
    expect(hit?.sessionId).toBe('sess-21');
    expect(index.hitTest(-500, -500)).toBeNull();
  });
});
