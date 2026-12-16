/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive M2 WebGL2 (with automatic Canvas2D fallback) preview app using
 * the deterministic synthetic fixture generator and all 4 spatial layouts.
 * Honors `?exportMode=1` to disable rAF auto-stepping and expose
 * `window.__AH_REPLAY_READY__` / `window.__AH_REPLAY_STEP__`.
 */

import { ChunkLoader } from './data/chunk-loader';
import { Camera2D } from './engine/camera';
import type { EndedMode } from './engine/lifecycle';
import { CanvasReplayScene } from './engine/scene';
import { installExportStepBridge } from './export/step-driver';
import { createSyntheticReplayFixture } from './fixtures/synthetic';
import { ALL_LAYOUT_MODES, type LayoutMode } from './layout/index';
import { createSceneRenderer } from './render/webgl2-renderer';

function parseLayoutParam(value: string | null): LayoutMode {
  if (value && (ALL_LAYOUT_MODES as readonly string[]).includes(value)) {
    return value as LayoutMode;
  }
  return 'milestone_cluster';
}

async function main(): Promise<void> {
  const params = new URLSearchParams(window.location.search);
  const exportMode = params.get('exportMode') === '1';
  const sessionCount = Number(params.get('sessions') ?? '24') || 24;
  const preferCanvas2D = params.get('renderer') === 'canvas2d';
  let layoutMode: LayoutMode = parseLayoutParam(params.get('layout'));

  const canvas = document.getElementById('canvas') as HTMLCanvasElement | null;
  const hud = document.getElementById('hud') as HTMLDivElement | null;
  const playBtn = document.getElementById('play-btn') as HTMLButtonElement | null;
  const fitBtn = document.getElementById('fit-btn') as HTMLButtonElement | null;
  const layoutBtn = document.getElementById('layout-btn') as HTMLButtonElement | null;
  const modeBtn = document.getElementById('mode-btn') as HTMLButtonElement | null;
  const scrubber = document.getElementById('scrubber') as HTMLInputElement | null;
  const statsEl = document.getElementById('stats') as HTMLSpanElement | null;

  if (!canvas) return;
  if (exportMode && hud) {
    hud.style.display = 'none';
  }

  const fixture = await createSyntheticReplayFixture({
    seed: 42,
    sessionCount,
    durationMs: 60000,
    buildAhrc: true,
  });

  const loader = fixture.ahrcBytes
    ? await ChunkLoader.fromMemoryAhrc(fixture.ahrcBytes)
    : await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);

  const dpr = window.devicePixelRatio || 1;
  const camera = new Camera2D({}, { width: window.innerWidth, height: window.innerHeight, dpr });
  const renderer = createSceneRenderer(canvas, { preferCanvas2D });
  renderer.resize(window.innerWidth, window.innerHeight, dpr);

  let endedMode: EndedMode = 'fade';
  const scene = new CanvasReplayScene(loader, {
    camera,
    renderer,
    layoutMode,
    lifecycleOptions: { endedMode },
    autoFitCamera: true,
  });

  if (layoutBtn) {
    layoutBtn.textContent = `Layout: ${layoutMode}`;
  }

  installExportStepBridge(scene, { timeMode: 'globalTimeMs' });

  if (exportMode) {
    await scene.stepFrame(0, scene.manifest.time_range.start_ms, { statelessLod: true });
    renderer.flush?.();
    return;
  }

  const startMs = scene.manifest.time_range.start_ms;
  const durationMs = scene.manifest.time_range.duration_ms;
  if (scrubber) {
    scrubber.max = String(durationMs);
  }

  let playing = true;
  let elapsedMs = 0;
  let frameIdx = 0;
  let lastWallMs = performance.now();

  let dragging = false;
  let lastPtrX = 0;
  let lastPtrY = 0;

  const switchLayout = (next: LayoutMode) => {
    layoutMode = next;
    scene.setLayoutMode(layoutMode);
    if (layoutBtn) {
      layoutBtn.textContent = `Layout: ${layoutMode}`;
    }
    camera.flyTo(camera.computeFitPose(scene.getLayoutBounds(), 80), performance.now());
  };

  window.addEventListener('resize', () => {
    const curDpr = window.devicePixelRatio || 1;
    camera.setViewport(window.innerWidth, window.innerHeight, curDpr);
    renderer.resize(window.innerWidth, window.innerHeight, curDpr);
  });

  window.addEventListener('keydown', ev => {
    if (ev.key === '1') switchLayout('milestone_cluster');
    else if (ev.key === '2') switchLayout('host_grid');
    else if (ev.key === '3') switchLayout('hierarchy_tree');
    else if (ev.key === '4') switchLayout('timeline_spiral');
  });

  canvas.addEventListener('pointerdown', ev => {
    dragging = true;
    lastPtrX = ev.clientX;
    lastPtrY = ev.clientY;
    canvas.classList.add('dragging');
    canvas.setPointerCapture(ev.pointerId);
  });

  canvas.addEventListener('pointermove', ev => {
    if (!dragging) return;
    camera.panByScreenDelta(ev.clientX - lastPtrX, ev.clientY - lastPtrY);
    lastPtrX = ev.clientX;
    lastPtrY = ev.clientY;
  });

  const stopDrag = () => {
    dragging = false;
    canvas.classList.remove('dragging');
  };
  canvas.addEventListener('pointerup', stopDrag);
  canvas.addEventListener('pointercancel', stopDrag);

  canvas.addEventListener(
    'wheel',
    ev => {
      ev.preventDefault();
      const factor = Math.exp(-ev.deltaY * 0.0015);
      camera.zoomByFactor(factor, ev.clientX, ev.clientY);
    },
    { passive: false },
  );

  playBtn?.addEventListener('click', () => {
    playing = !playing;
    playBtn.textContent = playing ? 'Pause' : 'Play';
  });

  fitBtn?.addEventListener('click', () => {
    camera.flyTo(camera.computeFitPose(scene.getLayoutBounds(), 80), performance.now());
  });

  layoutBtn?.addEventListener('click', () => {
    const idx = ALL_LAYOUT_MODES.indexOf(layoutMode);
    const next = ALL_LAYOUT_MODES[(idx + 1) % ALL_LAYOUT_MODES.length]!;
    switchLayout(next);
  });

  modeBtn?.addEventListener('click', () => {
    endedMode = endedMode === 'fade' ? 'tombstone' : 'fade';
    scene.setLifecycleOptions({ endedMode });
    modeBtn.textContent = `Ended: ${endedMode === 'fade' ? 'Fade' : 'Tombstone'}`;
  });

  scrubber?.addEventListener('input', () => {
    elapsedMs = Number(scrubber.value) || 0;
  });

  let stepping = false;
  const tick = (now: number) => {
    const dtMs = Math.min(100, Math.max(0, now - lastWallMs));
    lastWallMs = now;

    camera.stepFlight(now);
    camera.stepInertia(dtMs / 1000);

    if (playing) {
      elapsedMs = (elapsedMs + dtMs * 2) % durationMs;
      if (scrubber) scrubber.value = String(Math.floor(elapsedMs));
    }

    if (!stepping) {
      stepping = true;
      void scene
        .stepFrame(frameIdx++, startMs + elapsedMs)
        .then(res => {
          if (statsEl) {
            const backend = renderer.backend ?? 'canvas2d';
            statsEl.textContent = `${backend} | ${layoutMode} | t=${(elapsedMs / 1000).toFixed(1)}s | zoom=${camera.zoom.toFixed(2)}x | active=${res.activePanes} | visible=${res.visiblePanes}`;
          }
        })
        .finally(() => {
          stepping = false;
        });
    }

    requestAnimationFrame(tick);
  };

  requestAnimationFrame(tick);
}

void main();
