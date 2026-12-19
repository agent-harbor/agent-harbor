/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import { ChunkLoader } from '../data/chunk-loader';
import { Camera2D } from '../engine/camera';
import { CanvasReplayScene } from '../engine/scene';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import { GlobalTimelineClock } from '../playback/clock';
import { computeFleetHudMetrics } from '../ui/CaptionOverlay';
import type { LayoutMode } from '../layout/types';
import { ReplayController } from '../ui/controls';
import {
  PIN_COLORS,
  buildSparklineSvgPath,
  computeConcurrencySparkline,
  computeMilestoneBands,
  extractDeadAirBands,
  extractTimelinePins,
  formatReplayTimestamp,
  formatSpeedLabel,
} from '../ui/scrubber-model';

describe('Interactive controls, keyboard/pointer bindings & scrubber model', () => {
  it('test_keyboard_shortcuts_and_speed_stepping: dispatches exact state transitions for Space, [/], ,/., Shift+,/., f, 0, 1-4, i, click-to-follow & Esc', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 19,
      sessionCount: 8,
      durationMs: 40_000,
      buildAhrc: false,
    });
    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const camera = new Camera2D({}, { width: 1280, height: 720, dpr: 1 });
    const scene = new CanvasReplayScene(loader, { camera, autoFitCamera: true });
    const clock = GlobalTimelineClock.fromManifest(fixture.manifest, {
      initialTimeMs: fixture.manifest.time_range.start_ms + 10_000,
      initialSpeed: 1,
      playing: false,
    });

    const layoutsSeen: LayoutMode[] = [];
    const controller = new ReplayController({
      clock,
      camera,
      manifest: fixture.manifest,
      scene,
      onLayoutChange: mode => layoutsSeen.push(mode),
    });

    // Space toggles play / pause
    const rPlay = controller.handleKeyDown({ key: ' ', code: 'Space' });
    expect(rPlay.handled).toBe(true);
    expect(rPlay.action).toBe('toggle_play');
    expect(clock.isPlaying()).toBe(true);

    const rPause = controller.handleKeyDown({ key: ' ', code: 'Space' });
    expect(rPause.playing).toBe(false);
    expect(clock.isPlaying()).toBe(false);

    // [ / ] step speed presets down and up
    expect(controller.handleKeyDown({ key: '[' }).speed).toBe(0.25);
    expect(controller.handleKeyDown({ key: ']' }).speed).toBe(1);
    expect(controller.handleKeyDown({ key: ']' }).speed).toBe(5);
    expect(controller.handleKeyDown({ key: ']' }).speed).toBe(25);

    // , / . frame step
    const tBefore = clock.getTimeMs();
    const rFwd = controller.handleKeyDown({ key: '.' });
    expect(rFwd.action).toBe('step_frame_forward');
    expect(clock.getTimeMs()).toBe(tBefore + 16);

    const rBack = controller.handleKeyDown({ key: ',' });
    expect(rBack.action).toBe('step_frame_back');
    expect(clock.getTimeMs()).toBe(tBefore);

    // Shift + . / Shift + , event step
    const rEvFwd = controller.handleKeyDown({ key: '>', shiftKey: true });
    expect(rEvFwd.action).toBe('step_event_forward');
    expect(clock.getTimeMs()).toBeGreaterThan(tBefore);

    const afterEvFwd = clock.getTimeMs();
    const rEvBack = controller.handleKeyDown({ key: '<', shiftKey: true });
    expect(rEvBack.action).toBe('step_event_back');
    expect(clock.getTimeMs()).toBeLessThan(afterEvFwd);

    // 1-4 switch layout modes
    expect(controller.handleKeyDown({ key: '2' }).layoutMode).toBe('host_grid');
    expect(controller.handleKeyDown({ key: '3' }).layoutMode).toBe('hierarchy_tree');
    expect(controller.handleKeyDown({ key: '4' }).layoutMode).toBe('timeline_spiral');
    expect(controller.handleKeyDown({ key: '1' }).layoutMode).toBe('milestone_cluster');
    expect(layoutsSeen).toEqual([
      'host_grid',
      'hierarchy_tree',
      'timeline_spiral',
      'milestone_cluster',
    ]);

    // f fits active panes; 0 resets overview
    const rFit = controller.handleKeyDown({ key: 'f' }, 1000);
    expect(rFit.action).toBe('fit_active');
    expect(camera.isFlying()).toBe(true);
    camera.stepFlight(5000);
    expect(camera.isFlying()).toBe(false);

    const rReset = controller.handleKeyDown({ key: '0' }, 6000);
    expect(rReset.action).toBe('reset_view');
    expect(camera.isFlying()).toBe(true);
    camera.stepFlight(12000);

    // Click pane locks camera follow + opens Provenance Inspector drawer
    const pane0 = scene.getPaneRect('sess-000')!;
    const screenCenter = camera.worldToScreen(
      pane0.x + pane0.width / 2,
      pane0.y + pane0.height / 2,
    );
    controller.handlePointerDown(screenCenter.x, screenCenter.y, 13000);
    const clicked = controller.handlePointerUp(screenCenter.x, screenCenter.y, 13020);
    expect(clicked?.session_id).toBe('sess-000');
    expect(controller.getState().lockedSessionId).toBe('sess-000');
    expect(controller.getState().inspectedSessionId).toBe('sess-000');
    expect(controller.getState().drawerOpen).toBe(true);
    expect(camera.isFlying()).toBe(true);

    // Pressing `i` toggles the drawer closed then back open while staying locked
    expect(controller.handleKeyDown({ key: 'i' }).action).toBe('toggle_inspector');
    expect(controller.getState().drawerOpen).toBe(false);
    expect(controller.getState().lockedSessionId).toBe('sess-000');

    expect(controller.handleKeyDown({ key: 'i' }).action).toBe('toggle_inspector');
    expect(controller.getState().drawerOpen).toBe(true);

    // Drag pan (> 4px) releases camera lock and pans camera
    const cxBeforeDrag = camera.cx;
    controller.handlePointerDown(400, 300, 14000);
    controller.handlePointerMove(460, 320, 14020);
    controller.handlePointerUp(460, 320, 14030);
    expect(controller.getState().lockedSessionId).toBeNull();
    expect(camera.cx).not.toBe(cxBeforeDrag);

    // Esc releases lock and closes inspector drawer
    controller.focusAndInspectSession('sess-000', { nowMs: 15000 });
    const rEsc = controller.handleKeyDown({ key: 'Escape' });
    expect(rEsc.action).toBe('release_lock_and_close');
    expect(controller.getState().lockedSessionId).toBeNull();
    expect(controller.getState().drawerOpen).toBe(false);
    expect(controller.getState().inspectedSessionId).toBeNull();
  });

  it('ignores shortcuts when typing inside editable inputs except Escape', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 3,
      sessionCount: 3,
      buildAhrc: false,
    });
    const clock = GlobalTimelineClock.fromManifest(fixture.manifest);
    const camera = new Camera2D();
    const controller = new ReplayController({ clock, camera, manifest: fixture.manifest });

    controller.focusAndInspectSession('sess-000');
    const preventSpy = vi.fn();

    const ignored = controller.handleKeyDown({
      key: ' ',
      target: { tagName: 'INPUT' },
      preventDefault: preventSpy,
    });
    expect(ignored.handled).toBe(false);
    expect(clock.isPlaying()).toBe(false);
    expect(preventSpy).not.toHaveBeenCalled();

    // Escape still closes inspector even if focus is inside an input
    const escaped = controller.handleKeyDown({
      key: 'Escape',
      target: { tagName: 'INPUT' },
      preventDefault: preventSpy,
    });
    expect(escaped.handled).toBe(true);
    expect(controller.getState().drawerOpen).toBe(false);
    expect(preventSpy).toHaveBeenCalledTimes(1);
  });

  it('builds concurrency sparkline, milestone bands, dead-air bands, and color-coded event pins', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 42,
      sessionCount: 16,
      durationMs: 60_000,
      buildAhrc: false,
    });
    const manifest = {
      ...fixture.manifest,
      dead_air_spans: [
        {
          start_ms: fixture.manifest.time_range.start_ms + 10_000,
          end_ms: fixture.manifest.time_range.start_ms + 20_000,
          suggested_speed: 200,
        },
      ],
    };

    const sparkline = computeConcurrencySparkline(manifest, 64);
    expect(sparkline.bucketCount).toBe(64);
    expect(sparkline.maxConcurrency).toBeGreaterThan(0);
    expect(sparkline.maxConcurrency).toBeLessThanOrEqual(16);
    expect(sparkline.normalized.every(v => v >= 0 && v <= 1)).toBe(true);

    const svgPath = buildSparklineSvgPath(sparkline, 800, 36);
    expect(svgPath.startsWith('M 0 36.00')).toBe(true);
    expect(svgPath.endsWith('Z')).toBe(true);

    const bands = computeMilestoneBands(manifest);
    expect(bands).toHaveLength(3);
    expect(bands[0]!.id).toBe('M0');

    const deadAir = extractDeadAirBands(manifest);
    expect(deadAir).toHaveLength(1);
    expect(deadAir[0]!.startFrac).toBeCloseTo(1 / 6, 5);
    expect(deadAir[0]!.endFrac).toBeCloseTo(2 / 6, 5);

    const pins = extractTimelinePins(manifest);
    const inboxPin = pins.find(p => p.category === 'inbox');
    const antiHaltingPin = pins.find(p => p.category === 'anti_halting');
    const milestonePin = pins.find(p => p.category === 'milestone');

    expect(inboxPin).toBeDefined();
    expect(inboxPin!.color).toBe(PIN_COLORS.inbox); // amber #F59E0B

    expect(antiHaltingPin).toBeDefined();
    expect(antiHaltingPin!.color).toBe(PIN_COLORS.antiHaltingPrimary); // crimson #EF4444
    expect(antiHaltingPin!.secondaryColor).toBe(PIN_COLORS.antiHaltingRecovery); // emerald #10B981

    expect(milestonePin).toBeDefined();
    expect(milestonePin!.color).toBe(PIN_COLORS.milestone);

    // Fleet HUD metrics at midpoint
    const midMetrics = computeFleetHudMetrics(
      manifest,
      manifest.time_range.start_ms + manifest.time_range.duration_ms / 2,
    );
    expect(midMetrics.totalSessions).toBe(16);
    expect(midMetrics.activeSessions).toBeGreaterThan(0);

    // Formatting helpers
    expect(
      formatReplayTimestamp(manifest.time_range.start_ms + 65_400, manifest.time_range.start_ms),
    ).toBe('01:05.4');
    expect(formatSpeedLabel(0.25)).toBe('0.25×');
    expect(formatSpeedLabel(100)).toBe('100×');
  });
});
