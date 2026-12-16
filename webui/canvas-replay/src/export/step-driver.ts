/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Deterministic `window.__AH_REPLAY_STEP__` & `window.__AH_REPLAY_READY__`
 * bridge for `?exportMode=1` headless frame stepping (`ICSR-AREQ11`).
 */

import type { CameraPose } from '../engine/camera';
import type { CanvasReplayScene } from '../engine/scene';
import type { SceneRenderFrame } from '../render/canvas2d-renderer';

export interface ReplayStepHookResult {
  readonly frameIdx: number;
  readonly replayMs: number;
  readonly videoTimeS: number;
  readonly activePanes: number;
  readonly visiblePanes: number;
  readonly frameSha256: string;
}

export type ReplayStepHookFn = (frameIdx: number, timeArg: number) => Promise<ReplayStepHookResult>;

export interface ReplayExportWindow {
  __AH_REPLAY_READY__?: boolean;
  __AH_REPLAY_STEP__?: ReplayStepHookFn;
}

export interface InstallExportStepBridgeOptions {
  /** Target global object (defaults to globalThis). */
  target?: ReplayExportWindow;
  /**
   * Interpret the second argument of `__AH_REPLAY_STEP__(frameIdx, timeArg)`:
   *   - `'globalTimeMs'` (default): `timeArg` is `globalTimeMs` directly
   *   - `'videoTimeS'`: `timeArg` is presentation seconds `videoTimeS` mapped via `mapVideoTimeToReplayMs`
   */
  timeMode?: 'globalTimeMs' | 'videoTimeS';
  /** Optional mapping from presentation seconds to replay world ms (for M3/M4 choreography). */
  mapVideoTimeToReplayMs?: (videoTimeS: number) => number;
  /** Optional deterministic camera pose evaluator per step. */
  evaluateCameraPose?: (frameIdx: number, globalTimeMs: number, videoTimeS: number) => CameraPose;
  /** Optional callback to obtain rendered RGBA pixels for pixel-level hashing (e.g. from canvas). */
  readFrameBytes?: () => Uint8Array | null;
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  if (typeof crypto !== 'undefined' && crypto.subtle) {
    const digest = await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>);
    const arr = new Uint8Array(digest);
    let hex = '';
    for (let i = 0; i < arr.length; i++) {
      hex += arr[i]!.toString(16).padStart(2, '0');
    }
    return hex;
  }
  // Deterministic 64-bit FNV-1a fallback if WebCrypto is unavailable.
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i]!;
    h1 = Math.imul(h1 ^ b, 0x01000193) >>> 0;
    h2 = Math.imul(h2 ^ b, 0x85ebca6b) >>> 0;
  }
  return `${h1.toString(16).padStart(8, '0')}${h2.toString(16).padStart(8, '0')}`;
}

/**
 * Compute a deterministic canonical SHA-256 digest of a `SceneRenderFrame`'s
 * visible pane geometry, lifecycle curves, LOD tiers, throughput heat, and
 * decoded terminal cells / Medium-LOD rasters.
 */
export async function computeFrameStateSha256(frame: SceneRenderFrame): Promise<string> {
  const summary = {
    frameIdx: frame.frameIdx,
    globalTimeMs: frame.globalTimeMs,
    videoTimeS: Math.round(frame.videoTimeS * 1e6) / 1e6,
    camera: {
      cx: Math.round(frame.camera.cx * 1e4) / 1e4,
      cy: Math.round(frame.camera.cy * 1e4) / 1e4,
      zoom: Math.round(frame.camera.zoom * 1e6) / 1e6,
    },
    activePaneCount: frame.activePaneCount,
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

/**
 * Install `window.__AH_REPLAY_READY__` and `window.__AH_REPLAY_STEP__` bound to
 * `scene`. Returns a cleanup function that removes the globals.
 */
export function installExportStepBridge(
  scene: CanvasReplayScene,
  options: InstallExportStepBridgeOptions = {},
): () => void {
  const target: ReplayExportWindow =
    options.target ?? (globalThis as unknown as ReplayExportWindow);
  const timeMode = options.timeMode ?? 'globalTimeMs';
  const startMs = scene.manifest.time_range.start_ms;

  const stepFn: ReplayStepHookFn = async (frameIdx: number, timeArg: number) => {
    let globalTimeMs: number;
    let videoTimeS: number;

    if (timeMode === 'videoTimeS') {
      videoTimeS = timeArg;
      globalTimeMs = options.mapVideoTimeToReplayMs
        ? options.mapVideoTimeToReplayMs(videoTimeS)
        : startMs + videoTimeS * 1000;
    } else {
      globalTimeMs = timeArg;
      videoTimeS = (globalTimeMs - startMs) / 1000;
    }

    const cameraPose = options.evaluateCameraPose?.(frameIdx, globalTimeMs, videoTimeS);
    const result = await scene.stepFrame(frameIdx, globalTimeMs, {
      videoTimeS,
      ...(cameraPose ? { cameraPose } : {}),
      statelessLod: true,
    });

    const rawPixels = options.readFrameBytes?.();
    const frameSha256 = rawPixels
      ? await sha256Hex(rawPixels)
      : await computeFrameStateSha256(result.frame);

    return {
      frameIdx: result.frameIdx,
      replayMs: result.replayMs,
      videoTimeS: result.videoTimeS,
      activePanes: result.activePanes,
      visiblePanes: result.visiblePanes,
      frameSha256,
    };
  };

  target.__AH_REPLAY_STEP__ = stepFn;
  target.__AH_REPLAY_READY__ = true;

  return () => {
    if (target.__AH_REPLAY_STEP__ === stepFn) {
      delete target.__AH_REPLAY_STEP__;
    }
    target.__AH_REPLAY_READY__ = false;
  };
}
