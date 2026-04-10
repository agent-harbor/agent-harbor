/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

const IDEAL_FRAME_MS = 1000 / 60;
const MAX_DELTA_MS = 64;

export function getDeltaFrames(deltaMs: number): number {
  if (!Number.isFinite(deltaMs) || deltaMs <= 0) {
    return 1;
  }

  return Math.max(0.25, Math.min(deltaMs, MAX_DELTA_MS) / IDEAL_FRAME_MS);
}

export function scalePerFrameDecay(baseFactor: number, deltaFrames: number): number {
  return Math.pow(baseFactor, deltaFrames);
}

export function scalePerFrameLerp(baseFactor: number, deltaFrames: number): number {
  return 1 - Math.pow(1 - baseFactor, deltaFrames);
}
