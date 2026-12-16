/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Three-tier Level of Detail (LOD) selector with ±8% hysteresis deadband and
 * semantic status rim color mapping (`specs/Infinite-Canvas-Session-Replay.md`
 * §2 ICSR-AREQ5, §5.4).
 */

import type { SemanticPaneStatus } from '../engine/lifecycle';

export type LodTier = 'far' | 'medium' | 'close';

/** Thresholds in projected device pixels (§5.4). */
export const LOD_FAR_TO_MEDIUM_PX = 64;
export const LOD_MEDIUM_TO_FAR_PX = 56;
export const LOD_MEDIUM_TO_CLOSE_PX = 256;
export const LOD_CLOSE_TO_MEDIUM_PX = 224;
export const LOD_NOMINAL_FAR_MEDIUM_PX = 60;
export const LOD_NOMINAL_MEDIUM_CLOSE_PX = 240;

export const STATUS_RIM_COLORS: Readonly<Record<SemanticPaneStatus, string>> = {
  running: '#3B82F6', // cobalt
  awaiting_input: '#F59E0B', // amber
  anti_halting: '#EF4444', // crimson
  anti_halting_recovered: '#10B981', // emerald
  error: '#F43F5E', // rose
  completed: '#64748B', // muted slate
};

/**
 * Select the rendering LOD tier for a pane with projected width `projectedWidthPx`.
 * When `previousTier` is provided, applies the §5.4 hysteresis deadband
 * (`56/64 px` and `224/256 px`) to prevent zoom flicker.
 */
export function selectLodTier(projectedWidthPx: number, previousTier?: LodTier): LodTier {
  if (!previousTier) {
    if (projectedWidthPx >= LOD_NOMINAL_MEDIUM_CLOSE_PX) return 'close';
    if (projectedWidthPx >= LOD_NOMINAL_FAR_MEDIUM_PX) return 'medium';
    return 'far';
  }

  switch (previousTier) {
    case 'far':
      if (projectedWidthPx >= LOD_MEDIUM_TO_CLOSE_PX) return 'close';
      if (projectedWidthPx >= LOD_FAR_TO_MEDIUM_PX) return 'medium';
      return 'far';
    case 'medium':
      if (projectedWidthPx >= LOD_MEDIUM_TO_CLOSE_PX) return 'close';
      if (projectedWidthPx <= LOD_MEDIUM_TO_FAR_PX) return 'far';
      return 'medium';
    case 'close':
      if (projectedWidthPx <= LOD_MEDIUM_TO_FAR_PX) return 'far';
      if (projectedWidthPx <= LOD_CLOSE_TO_MEDIUM_PX) return 'medium';
      return 'close';
  }
}

/**
 * Interpolate a hex color string smoothly between crimson (`#EF4444`) and
 * emerald (`#10B981`) for anti-halting recovery transitions.
 */
export function resolveStatusRimColor(
  status: SemanticPaneStatus,
  antiHaltingRecoveryProgress = 0,
): string {
  if (status === 'anti_halting' || status === 'anti_halting_recovered') {
    const t = Math.min(1, Math.max(0, antiHaltingRecoveryProgress));
    const r = Math.round(0xef + (0x10 - 0xef) * t);
    const g = Math.round(0x44 + (0xb9 - 0x44) * t);
    const b = Math.round(0x44 + (0x81 - 0x44) * t);
    return `rgb(${r}, ${g}, ${b})`;
  }
  return STATUS_RIM_COLORS[status];
}
