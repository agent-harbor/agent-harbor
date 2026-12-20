/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Deterministic `window.__AH_REPLAY_STEP__` & `window.__AH_REPLAY_READY__`
 * bridge for `?exportMode=1` headless 4K60 video export (`ICSR-AREQ11`).
 *
 * In `?exportMode=1`:
 *   - Wall-clock `requestAnimationFrame` auto-stepping is disabled.
 *   - Font loading (`document.fonts.ready`) and initial asset hydration finish
 *     before setting `window.__AH_REPLAY_READY__ = true`.
 *   - Each `await window.__AH_REPLAY_STEP__(frameIdx, videoTimeS)` evaluates
 *     the exact M1–M3 scene/camera/choreography state machine at `videoTimeS`,
 *     awaits all required binary `AHCF` chunks, renders one complete frame,
 *     flushes the GPU (`gl.finish()`), and returns deterministic SHA-256 digests.
 */

import type { CameraPose } from '../engine/camera';
import type { LifecycleOptions } from '../engine/lifecycle';
import type { CanvasReplayScene } from '../engine/scene';
import {
  createSceneCameraTargetResolver,
  type CameraTargetResolver,
  type ChoreographyEngine,
  type ChoreographyFrameDirective,
} from '../playback/choreography';
import type { RendererBackend, SceneRenderFrame, SceneRenderer } from '../render/canvas2d-renderer';

export interface ReplayStepHookResult {
  readonly frameIdx: number;
  readonly replayMs: number;
  readonly videoTimeS: number;
  readonly activePanes: number;
  readonly visiblePanes: number;
  readonly frameSha256: string;
  readonly stateSha256?: string;
  readonly speed?: number;
  readonly spotlightDim?: number;
  readonly focusedSessionId?: string | null;
  readonly activeCaptionCount?: number;
  readonly rgbaByteLength?: number;
}

export type ReplayStepHookFn = (frameIdx: number, timeArg: number) => Promise<ReplayStepHookResult>;

export interface ReplayExportInfo {
  readonly ready: boolean;
  readonly exportMode: boolean;
  readonly backend: RendererBackend | 'headless';
  readonly width: number;
  readonly height: number;
  readonly dpr: number;
  readonly sessionCount: number;
  readonly durationS: number;
  readonly fps: number;
  readonly hasChoreography: boolean;
}

export interface ReplayExportWindow {
  __AH_REPLAY_READY__?: boolean;
  __AH_REPLAY_STEP__?: ReplayStepHookFn;
  __AH_REPLAY_INFO__?: ReplayExportInfo;
  __AH_REPLAY_ERROR__?: string;
}

export interface ExportFrameSteppedDetail {
  readonly frameIdx: number;
  readonly directive: ChoreographyFrameDirective | null;
  readonly frame: SceneRenderFrame;
  readonly result: ReplayStepHookResult;
}

export interface InstallExportStepBridgeOptions {
  /** Target global object (defaults to globalThis). */
  target?: ReplayExportWindow;
  /**
   * Interpret the second argument of `__AH_REPLAY_STEP__(frameIdx, timeArg)`:
   *   - `'globalTimeMs'`: `timeArg` is `globalTimeMs` directly (default when no choreography is supplied)
   *   - `'videoTimeS'`: `timeArg` is presentation seconds `videoTimeS` (default when `choreography` is supplied)
   */
  timeMode?: 'globalTimeMs' | 'videoTimeS';
  /** Optional M3 ChoreographyEngine driving time-warp, camera flights, captions, and spotlighting. */
  choreography?: ChoreographyEngine;
  /** Optional custom CameraTargetResolver (defaults to `createSceneCameraTargetResolver(scene)`). */
  cameraTargetResolver?: CameraTargetResolver;
  /** Optional renderer to flush (`gl.finish()`) and optionally read pixels from after every step. */
  renderer?: SceneRenderer;
  /** If true and `readFrameBytes` is omitted, hash RGBA pixels via `renderer.readRgbaPixels()`. */
  hashPixels?: boolean;
  /** Optional mapping from presentation seconds to replay world ms (ignored when `choreography` is set). */
  mapVideoTimeToReplayMs?: (videoTimeS: number) => number;
  /** Optional deterministic camera pose evaluator per step (overrides choreography camera if provided). */
  evaluateCameraPose?: (frameIdx: number, globalTimeMs: number, videoTimeS: number) => CameraPose;
  /** Optional callback to obtain rendered RGBA pixels for pixel-level hashing (e.g. from canvas). */
  readFrameBytes?: () => Uint8Array | null;
  /** Optional synchronous callback invoked after `scene.stepFrame` and before `renderer.flush()`. */
  onFrameStepped?: (detail: ExportFrameSteppedDetail) => void;
  /** Optional metadata overrides published on `window.__AH_REPLAY_INFO__`. */
  info?: Partial<ReplayExportInfo>;
}

export interface PrepareExportStepBridgeOptions extends InstallExportStepBridgeOptions {
  /** Whether to await `document.fonts.ready` before marking ready (default: true). */
  awaitFonts?: boolean;
  /** Whether to preload Far-LOD throughput series before marking ready (default: true). */
  preloadThroughput?: boolean;
  /** Whether to execute an initial warmup frame at t=0 so shaders/atlases compile before export (default: true). */
  warmUpFrame?: boolean;
}

/**
 * Detect whether the query string enables deterministic offline export mode
 * (`?exportMode=1` or `?exportMode=true`).
 */
export function isExportModeSearch(search?: string): boolean {
  const raw =
    search ??
    (typeof window !== 'undefined' && typeof window.location?.search === 'string'
      ? window.location.search
      : '');
  if (!raw) return false;
  const params = new URLSearchParams(raw.startsWith('?') ? raw : `?${raw}`);
  const value = params.get('exportMode');
  return value === '1' || value === 'true';
}

/**
 * Await webfont readiness when running inside a browser document so monospace
 * glyph atlas rasterization is 100% deterministic across export runs.
 */
export async function waitForExportFontsReady(): Promise<void> {
  if (typeof document === 'undefined') return;
  const fontSet = (document as unknown as { fonts?: { ready?: Promise<unknown> } }).fonts;
  if (fontSet && fontSet.ready) {
    await fontSet.ready;
  }
}

export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  if (typeof crypto !== 'undefined' && crypto.subtle) {
    const digest = await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>);
    const arr = new Uint8Array(digest);
    let hex = '';
    for (let i = 0; i < arr.length; i++) {
      hex += arr[i]!.toString(16).padStart(2, '0');
    }
    return hex;
  }
  // Deterministic 256-bit fallback if WebCrypto is unavailable.
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  let h3 = 0x85ebca6b;
  let h4 = 0xc2b2ae35;
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i]!;
    h1 = Math.imul(h1 ^ b, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ b, 0x85ebca6b) >>> 0;
    h3 = Math.imul(h3 ^ b, 0xc2b2ae35) >>> 0;
    h4 = Math.imul(h4 ^ b, 0x27d4eb2f) >>> 0;
  }
  return [h1, h2, h3, h4, h1 ^ h3, h2 ^ h4, h1 ^ h2, h3 ^ h4]
    .map(v => (v >>> 0).toString(16).padStart(8, '0'))
    .join('');
}

/**
 * Compute a deterministic canonical SHA-256 digest of a `SceneRenderFrame`'s
 * visible pane geometry, lifecycle curves, LOD tiers, throughput heat,
 * decoded terminal cells / Medium-LOD rasters, and optional choreography overlays.
 */
export async function computeFrameStateSha256(
  frame: SceneRenderFrame,
  directive?: ChoreographyFrameDirective | null,
): Promise<string> {
  const summary = {
    frameIdx: frame.frameIdx,
    globalTimeMs: Math.round(frame.globalTimeMs * 1e3) / 1e3,
    videoTimeS: Math.round(frame.videoTimeS * 1e6) / 1e6,
    camera: {
      cx: Math.round(frame.camera.cx * 1e4) / 1e4,
      cy: Math.round(frame.camera.cy * 1e4) / 1e4,
      zoom: Math.round(frame.camera.zoom * 1e6) / 1e6,
    },
    activePaneCount: frame.activePaneCount,
    spotlightDim: Math.round((frame.spotlightDim ?? 1) * 1e6) / 1e6,
    focusedSessionId: frame.focusedSessionId ?? null,
    captions: directive
      ? directive.activeCaptions.map(c => ({
          title: c.marker.title,
          badge: c.marker.badge ?? null,
          opacity: Math.round(c.opacity * 1e6) / 1e6,
        }))
      : [],
    panes: frame.visiblePanes.map(p => ({
      id: p.session.session_id,
      lod: p.lod,
      phase: p.lifecycle.phase,
      scale: Math.round(p.lifecycle.scale * 1e6) / 1e6,
      opacity: Math.round(p.lifecycle.opacity * 1e6) / 1e6,
      status: p.lifecycle.status,
      bps: p.throughput.bytesPerSec,
      gridTs: p.cellGrid?.tsMs ?? null,
      gridCursor: p.cellGrid ? [p.cellGrid.cursor.col, p.cellGrid.cursor.row] : null,
      gridChecksum: p.cellGrid ? hashUint32Array(p.cellGrid.codepoints) : null,
      rasterChecksum: p.medLodRaster ? hashUint8Array(p.medLodRaster.coverage) : null,
    })),
  };
  const encoded = new TextEncoder().encode(JSON.stringify(summary));
  return sha256Hex(encoded);
}

function hashUint32Array(arr: Uint32Array): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < arr.length; i++) {
    h = Math.imul(h ^ arr[i]!, 16777619) >>> 0;
  }
  return h;
}

function hashUint8Array(arr: Uint8Array): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < arr.length; i++) {
    h = Math.imul(h ^ arr[i]!, 16777619) >>> 0;
  }
  return h;
}

function buildChoreographyLifecycleOptions(
  choreography: ChoreographyEngine,
  speed: number,
): LifecycleOptions {
  const doc = choreography.document;
  const opts: LifecycleOptions = {
    playbackSpeed: speed,
    scaleDurationsBySpeed: true,
  };
  if (doc.ended_mode !== undefined) {
    opts.endedMode = doc.ended_mode;
  }
  if (doc.linger_presentation_s !== undefined) {
    opts.lingerDurationMs = doc.linger_presentation_s * 1000;
  }
  return opts;
}

/**
 * Install `window.__AH_REPLAY_READY__` and `window.__AH_REPLAY_STEP__` bound to
 * `scene` (and optional `ChoreographyEngine` + `SceneRenderer`). Returns a
 * cleanup function that removes the globals.
 */
export function installExportStepBridge(
  scene: CanvasReplayScene,
  options: InstallExportStepBridgeOptions = {},
): () => void {
  const target: ReplayExportWindow =
    options.target ?? (globalThis as unknown as ReplayExportWindow);
  const choreography = options.choreography ?? null;
  const timeMode = options.timeMode ?? (choreography ? 'videoTimeS' : 'globalTimeMs');
  const startMs = scene.manifest.time_range.start_ms;
  const resolver =
    options.cameraTargetResolver ?? (choreography ? createSceneCameraTargetResolver(scene) : null);

  if (choreography?.document.initial_layout) {
    scene.setLayoutMode(choreography.document.initial_layout);
  }

  const stepFn: ReplayStepHookFn = async (frameIdx: number, timeArg: number) => {
    let globalTimeMs: number;
    let videoTimeS: number;
    let directive: ChoreographyFrameDirective | null = null;

    if (timeMode === 'videoTimeS') {
      videoTimeS = timeArg;
      if (choreography) {
        directive = choreography.evaluateFrame(videoTimeS, resolver ?? undefined);
        globalTimeMs = directive.globalTimeMs;
      } else {
        globalTimeMs = options.mapVideoTimeToReplayMs
          ? options.mapVideoTimeToReplayMs(videoTimeS)
          : startMs + videoTimeS * 1000;
      }
    } else {
      globalTimeMs = timeArg;
      videoTimeS = (globalTimeMs - startMs) / 1000;
      if (choreography) {
        directive = choreography.evaluateFrame(videoTimeS, resolver ?? undefined);
      }
    }

    const explicitPose = options.evaluateCameraPose?.(frameIdx, globalTimeMs, videoTimeS);
    const cameraPose = explicitPose ?? directive?.cameraPose ?? undefined;
    const lifecycleOptions =
      choreography && directive
        ? buildChoreographyLifecycleOptions(choreography, directive.speed)
        : undefined;

    const result = await scene.stepFrame(frameIdx, globalTimeMs, {
      videoTimeS,
      ...(cameraPose ? { cameraPose } : {}),
      ...(lifecycleOptions ? { lifecycleOptions } : {}),
      ...(directive
        ? {
            spotlightDim: directive.spotlightDim,
            focusedSessionId: directive.focusedSessionId,
          }
        : {}),
      statelessLod: true,
    });

    // Guarantee GPU command completion (gl.finish()) before pixel readback / screenshot capture.
    options.renderer?.flush?.();

    const stateSha256 = await computeFrameStateSha256(result.frame, directive);

    const rawPixels =
      options.readFrameBytes?.() ??
      (options.hashPixels ? (options.renderer?.readRgbaPixels?.() ?? null) : null);
    const frameSha256 = rawPixels ? await sha256Hex(rawPixels) : stateSha256;

    const hookResult: ReplayStepHookResult = {
      frameIdx: result.frameIdx,
      replayMs: result.replayMs,
      videoTimeS: result.videoTimeS,
      activePanes: result.activePanes,
      visiblePanes: result.visiblePanes,
      frameSha256,
      stateSha256,
      ...(directive
        ? {
            speed: directive.speed,
            spotlightDim: directive.spotlightDim,
            focusedSessionId: directive.focusedSessionId,
            activeCaptionCount: directive.activeCaptions.length,
          }
        : {}),
      ...(rawPixels ? { rgbaByteLength: rawPixels.byteLength } : {}),
    };

    options.onFrameStepped?.({
      frameIdx: result.frameIdx,
      directive,
      frame: result.frame,
      result: hookResult,
    });

    return hookResult;
  };

  const info: ReplayExportInfo = {
    ready: true,
    exportMode: true,
    backend: options.renderer?.backend ?? 'headless',
    width: scene.camera.viewportWidth,
    height: scene.camera.viewportHeight,
    dpr: scene.camera.dpr,
    sessionCount: scene.manifest.sessions.length,
    durationS: choreography?.durationS ?? scene.manifest.time_range.duration_ms / 1000,
    fps: choreography?.document.fps ?? 60,
    hasChoreography: choreography !== null,
    ...options.info,
  };

  target.__AH_REPLAY_STEP__ = stepFn;
  target.__AH_REPLAY_INFO__ = info;
  delete target.__AH_REPLAY_ERROR__;
  target.__AH_REPLAY_READY__ = true;

  return () => {
    if (target.__AH_REPLAY_STEP__ === stepFn) {
      delete target.__AH_REPLAY_STEP__;
    }
    delete target.__AH_REPLAY_INFO__;
    target.__AH_REPLAY_READY__ = false;
  };
}

/**
 * Full async export-mode bootstrap: awaits webfont readiness, preloads
 * throughput series, installs the deterministic step bridge, optionally runs a
 * warmup frame so WebGL2 shaders & glyph atlas textures finish compiling, and
 * finally signals `window.__AH_REPLAY_READY__ = true`.
 */
export async function prepareExportStepBridge(
  scene: CanvasReplayScene,
  options: PrepareExportStepBridgeOptions = {},
): Promise<() => void> {
  const target: ReplayExportWindow =
    options.target ?? (globalThis as unknown as ReplayExportWindow);
  target.__AH_REPLAY_READY__ = false;
  delete target.__AH_REPLAY_ERROR__;

  try {
    if (options.awaitFonts ?? true) {
      await waitForExportFontsReady();
    }
    if (options.preloadThroughput ?? true) {
      await scene.chunkLoader.preloadThroughputSeries();
    }

    const uninstall = installExportStepBridge(scene, options);
    // Keep READY=false during optional warmup step so the CDP driver never races.
    if (options.warmUpFrame ?? true) {
      target.__AH_REPLAY_READY__ = false;
      const initialArg =
        (options.timeMode ?? (options.choreography ? 'videoTimeS' : 'globalTimeMs')) ===
        'videoTimeS'
          ? 0
          : scene.manifest.time_range.start_ms;
      await target.__AH_REPLAY_STEP__!(0, initialArg);
      target.__AH_REPLAY_READY__ = true;
    }

    return uninstall;
  } catch (err) {
    target.__AH_REPLAY_ERROR__ = err instanceof Error ? err.message : String(err);
    target.__AH_REPLAY_READY__ = false;
    throw err;
  }
}
