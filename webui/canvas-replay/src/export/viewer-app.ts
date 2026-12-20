/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Standalone zero-external-dependency viewer application booted by
 * `ah replay canvas serve` and `ah replay canvas export` (`ICSR-AREQ11`).
 *
 * Loads either a directory bundle (`?manifest=/bundle/replay-manifest.json`)
 * or a single-file `.ahrc` container (`?ahrc=/bundle.ahrc`), optional
 * choreography (`?choreography=/choreography.json`), and honors `?exportMode=1`
 * to disable wall-clock `rAF` timing and expose `window.__AH_REPLAY_READY__`
 * and `window.__AH_REPLAY_STEP__(frameIdx, videoTimeS)`.
 */

import { ChunkLoader, type ChunkLoaderOptions } from '../data/chunk-loader';
import { Camera2D } from '../engine/camera';
import type { EndedMode } from '../engine/lifecycle';
import { CanvasReplayScene } from '../engine/scene';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import { ALL_LAYOUT_MODES, type LayoutMode } from '../layout/index';
import { ChoreographyEngine, type ChoreographyFrameDirective } from '../playback/choreography';
import type { SceneRenderFrame } from '../render/canvas2d-renderer';
import { createSceneRenderer } from '../render/webgl2-renderer';
import {
  isExportModeSearch,
  prepareExportStepBridge,
  type ReplayExportWindow,
} from './step-driver';

export interface ViewerBootOptions {
  /** Override query string (defaults to `window.location.search`). */
  search?: string;
  /** Target canvas element (defaults to `#canvas`). */
  canvas?: HTMLCanvasElement;
  /** Optional caption overlay root element (defaults to `#captions`). */
  captionsEl?: HTMLElement | null;
  /** Optional cinematic HUD overlay root element (defaults to `#cinematic-hud`). */
  cinematicHudEl?: HTMLElement | null;
  /** Optional interactive HUD bar element (defaults to `#hud`). */
  interactiveHudEl?: HTMLElement | null;
}

function parseLayoutParam(value: string | null): LayoutMode | null {
  if (value && (ALL_LAYOUT_MODES as readonly string[]).includes(value)) {
    return value as LayoutMode;
  }
  return null;
}

function formatReplayElapsed(ms: number): string {
  const clamped = Math.max(0, Math.floor(ms));
  const totalSec = Math.floor(clamped / 1000);
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  const frac = Math.floor((clamped % 1000) / 100);
  const hh = hours > 0 ? `${String(hours).padStart(2, '0')}:` : '';
  return `${hh}${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}.${frac}`;
}

function createServerZstdDecompressor(
  endpoint: string,
): (bytes: Uint8Array) => Promise<Uint8Array> {
  return async (bytes: Uint8Array) => {
    const res = await fetch(endpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/octet-stream' },
      body: bytes as Uint8Array<ArrayBuffer>,
    });
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} decompressing zstd chunk via '${endpoint}'`);
    }
    return new Uint8Array(await res.arrayBuffer());
  };
}

function renderCaptionsDom(
  container: HTMLElement | null,
  directive: ChoreographyFrameDirective | null,
): void {
  if (!container) return;
  if (!directive || directive.activeCaptions.length === 0) {
    container.replaceChildren();
    container.style.display = 'none';
    return;
  }

  container.style.display = 'flex';
  const nodes: HTMLElement[] = [];
  for (const cap of directive.activeCaptions) {
    if (cap.opacity <= 0.001) continue;
    const card = document.createElement('div');
    card.style.opacity = cap.opacity.toFixed(4);
    card.style.background = 'rgba(9, 13, 22, 0.86)';
    card.style.border = '1px solid rgba(56, 189, 248, 0.35)';
    card.style.borderLeft = '4px solid #38BDF8';
    card.style.borderRadius = '8px';
    card.style.padding = '12px 18px';
    card.style.maxWidth = '720px';
    card.style.boxShadow = '0 10px 30px rgba(0, 0, 0, 0.45)';

    if (cap.marker.badge) {
      const badge = document.createElement('div');
      badge.textContent = cap.marker.badge;
      badge.style.fontSize = '11px';
      badge.style.fontWeight = '700';
      badge.style.letterSpacing = '0.08em';
      badge.style.color = '#38BDF8';
      badge.style.marginBottom = '4px';
      card.appendChild(badge);
    }

    const title = document.createElement('div');
    title.textContent = cap.marker.title;
    title.style.fontSize = '20px';
    title.style.fontWeight = '700';
    title.style.color = '#F8FAFC';
    card.appendChild(title);

    if (cap.marker.subtitle) {
      const sub = document.createElement('div');
      sub.textContent = cap.marker.subtitle;
      sub.style.fontSize = '13px';
      sub.style.color = '#94A3B8';
      sub.style.marginTop = '4px';
      card.appendChild(sub);
    }

    nodes.push(card);
  }
  container.replaceChildren(...nodes);
}

function renderCinematicHudDom(
  container: HTMLElement | null,
  directive: ChoreographyFrameDirective | null,
  frame: SceneRenderFrame,
  startMs: number,
): void {
  if (!container) return;
  const hud = directive?.hud;
  if (!hud || (!hud.show_clock && !hud.show_speed_badge && !hud.show_fleet_counters)) {
    container.style.display = 'none';
    return;
  }

  container.style.display = 'flex';
  const parts: string[] = [];
  if (hud.show_clock) {
    parts.push(`T+${formatReplayElapsed(frame.globalTimeMs - startMs)}`);
  }
  if (hud.show_speed_badge && directive) {
    parts.push(`${directive.speed.toFixed(directive.speed >= 10 ? 0 : 1)}x`);
  }
  if (hud.show_fleet_counters) {
    parts.push(`ACTIVE ${frame.activePaneCount}/${frame.totalPaneCount}`);
  }
  container.textContent = parts.join('  ·  ');
}

/**
 * Boot the standalone Agent Harbor Infinite-Canvas Replay viewer.
 * Used directly by `ah replay canvas serve` and `ah replay canvas export`.
 */
export async function bootCanvasReplayViewer(options: ViewerBootOptions = {}): Promise<void> {
  const search = options.search ?? window.location.search;
  const params = new URLSearchParams(search);
  const exportMode = isExportModeSearch(search);
  const preferCanvas2D = params.get('renderer') === 'canvas2d';
  const manifestUrl = params.get('manifest');
  const ahrcUrl = params.get('ahrc');
  const choreographyUrl = params.get('choreography');
  const zstdEndpoint = params.get('zstdEndpoint') ?? '/__ah_decompress/zstd';
  const verifySha256 = params.get('verifySha256') === '1';

  const canvas = options.canvas ?? (document.getElementById('canvas') as HTMLCanvasElement | null);
  if (!canvas) {
    throw new Error('Canvas replay viewer requires a <canvas id="canvas"> element');
  }

  const interactiveHud =
    options.interactiveHudEl !== undefined
      ? options.interactiveHudEl
      : document.getElementById('hud');
  const captionsEl =
    options.captionsEl !== undefined ? options.captionsEl : document.getElementById('captions');
  const cinematicHudEl =
    options.cinematicHudEl !== undefined
      ? options.cinematicHudEl
      : document.getElementById('cinematic-hud');

  if (exportMode && interactiveHud) {
    interactiveHud.style.display = 'none';
  }

  const loaderOptions: ChunkLoaderOptions = {
    verifySha256,
    preloadThroughput: true,
    customDecompressors: {
      zstd: createServerZstdDecompressor(zstdEndpoint),
    },
  };

  let loader: ChunkLoader;
  if (ahrcUrl) {
    loader = await ChunkLoader.fromAhrcUrl(ahrcUrl, loaderOptions);
  } else if (manifestUrl) {
    loader = await ChunkLoader.fromDirectoryUrl(manifestUrl, loaderOptions);
  } else {
    const sessionCount = Number(params.get('sessions') ?? '24') || 24;
    const fixture = await createSyntheticReplayFixture({
      seed: 42,
      sessionCount,
      durationMs: 60000,
      buildAhrc: true,
    });
    loader = fixture.ahrcBytes
      ? await ChunkLoader.fromMemoryAhrc(fixture.ahrcBytes, loaderOptions)
      : await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files, loaderOptions);
  }

  let choreography: ChoreographyEngine | null = null;
  if (choreographyUrl) {
    const res = await fetch(choreographyUrl, { method: 'GET' });
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} loading choreography '${choreographyUrl}'`);
    }
    const text = await res.text();
    choreography = ChoreographyEngine.parse(text, {
      manifest: loader.manifest,
      defaultStartReplayMs: loader.manifest.time_range.start_ms,
    });
  }

  const dpr = window.devicePixelRatio || 1;
  const width = window.innerWidth || 1920;
  const height = window.innerHeight || 1080;

  let layoutMode: LayoutMode =
    parseLayoutParam(params.get('layout')) ??
    choreography?.document.initial_layout ??
    'milestone_cluster';
  let endedMode: EndedMode = choreography?.document.ended_mode ?? 'tombstone';

  const camera = new Camera2D({}, { width, height, dpr });
  const renderer = createSceneRenderer(canvas, {
    preferCanvas2D,
    preserveDrawingBuffer: true,
  });
  renderer.resize(width, height, dpr);

  const scene = new CanvasReplayScene(loader, {
    camera,
    renderer,
    layoutMode,
    lifecycleOptions: {
      endedMode,
      ...(choreography?.document.linger_presentation_s !== undefined
        ? { lingerDurationMs: choreography.document.linger_presentation_s * 1000 }
        : {}),
    },
    autoFitCamera: true,
  });

  const startMs = scene.manifest.time_range.start_ms;

  if (exportMode) {
    await prepareExportStepBridge(scene, {
      timeMode: 'videoTimeS',
      ...(choreography ? { choreography } : {}),
      renderer,
      hashPixels: params.get('hashPixels') === '1',
      onFrameStepped: ({ directive, frame }) => {
        renderCaptionsDom(captionsEl, directive);
        renderCinematicHudDom(cinematicHudEl, directive, frame, startMs);
      },
    });
    return;
  }

  // Interactive mode (`ah replay canvas serve`)
  await prepareExportStepBridge(scene, {
    timeMode: choreography ? 'videoTimeS' : 'globalTimeMs',
    ...(choreography ? { choreography } : {}),
    renderer,
    warmUpFrame: false,
  });

  const playBtn = document.getElementById('play-btn') as HTMLButtonElement | null;
  const fitBtn = document.getElementById('fit-btn') as HTMLButtonElement | null;
  const layoutBtn = document.getElementById('layout-btn') as HTMLButtonElement | null;
  const modeBtn = document.getElementById('mode-btn') as HTMLButtonElement | null;
  const scrubber = document.getElementById('scrubber') as HTMLInputElement | null;
  const statsEl = document.getElementById('stats') as HTMLSpanElement | null;

  const durationMs = Math.max(1, scene.manifest.time_range.duration_ms);
  if (scrubber) {
    scrubber.max = String(choreography ? Math.round(choreography.durationMs) : durationMs);
  }
  if (layoutBtn) {
    layoutBtn.textContent = `Layout: ${layoutMode}`;
  }
  if (modeBtn) {
    modeBtn.textContent = `Ended: ${endedMode === 'fade' ? 'Fade' : 'Tombstone'}`;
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
    if (ev.key === ' ') {
      ev.preventDefault();
      playing = !playing;
      if (playBtn) playBtn.textContent = playing ? 'Pause' : 'Play';
    } else if (ev.key === '1') {
      switchLayout('milestone_cluster');
    } else if (ev.key === '2') {
      switchLayout('host_grid');
    } else if (ev.key === '3') {
      switchLayout('hierarchy_tree');
    } else if (ev.key === '4') {
      switchLayout('timeline_spiral');
    } else if (ev.key === '0' || ev.key === 'f') {
      camera.flyTo(camera.computeFitPose(scene.getLayoutBounds(), 80), performance.now());
    }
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

    const totalSpanMs = choreography ? Math.max(1, choreography.durationMs) : durationMs;
    if (playing) {
      elapsedMs = (elapsedMs + dtMs) % totalSpanMs;
      if (scrubber) scrubber.value = String(Math.floor(elapsedMs));
    }

    if (!stepping) {
      stepping = true;
      const targetTimeMs = choreography
        ? choreography.videoTimeMsToGlobalTimeMs(elapsedMs)
        : startMs + elapsedMs;
      const directive = choreography ? choreography.evaluateFrame(elapsedMs / 1000) : null;
      void scene
        .stepFrame(frameIdx++, targetTimeMs, {
          videoTimeS: elapsedMs / 1000,
          ...(directive
            ? {
                spotlightDim: directive.spotlightDim,
                focusedSessionId: directive.focusedSessionId,
              }
            : {}),
        })
        .then(res => {
          renderCaptionsDom(captionsEl, directive);
          renderCinematicHudDom(cinematicHudEl, directive, res.frame, startMs);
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

/**
 * Convenience entrypoint that boots the viewer and records any fatal boot
 * error on `window.__AH_REPLAY_ERROR__` so headless CDP drivers fail fast.
 */
export function bootCanvasReplayViewerOrReportError(options: ViewerBootOptions = {}): void {
  void bootCanvasReplayViewer(options).catch(err => {
    const win = globalThis as unknown as ReplayExportWindow;
    win.__AH_REPLAY_ERROR__ = err instanceof Error ? err.message : String(err);
    win.__AH_REPLAY_READY__ = false;
    console.error('[ah-canvas-replay] viewer boot failed:', err);
  });
}
