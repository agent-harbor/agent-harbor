/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The burn-rate grade of a fleet activity frame: the tray icon's activity
 * states (specs/Agent-Harbor-GUI.md § Activity states), which
 * specs/Fleet-Balance/Fleet-Summary.md § Vital signs makes the one grading of
 * "are we below or above the desired token burn rate" for every surface that
 * shows it (the tray icon and its popup, the WebUI's fleet pulse strip and
 * dialog). The thresholds and the classification are the tray's
 * (`electron-app/src/main/tray-activity.ts`, the reference being ported to
 * Tier 1); a parity test holds them equal.
 *
 * Pure.
 */

/** The tray icon's activity state. */
export type BurnGrade =
  | 'idleFresh'
  | 'idleSettling'
  | 'idleCalm'
  | 'stalled'
  | 'low'
  | 'belowTarget'
  | 'nearTarget'
  | 'aboveTarget';

/** A token rate below this counts as stalled while agents are active (tokens/s). */
export const STALLED_RATE_THRESHOLD = 1;
/** Idle for less than this is fresh (ms). */
export const IDLE_FRESH_MS = 2 * 60 * 1000;
/** Idle for this or longer is calm (ms). */
export const IDLE_CALM_MS = 10 * 60 * 1000;

/** What the grade reads: the tray's `TrayActivity` fields it uses. */
export interface BurnInput {
  activeAgents: number;
  tokensPerSec: number;
  targetTokensPerSec: number;
  idleSinceMs?: number | null;
}

/** The grade of a frame at `nowMs`: the tray's `classifyActivity`. */
export function burnGrade(input: BurnInput, nowMs: number): BurnGrade {
  const { activeAgents, tokensPerSec, targetTokensPerSec, idleSinceMs } = input;
  if (activeAgents <= 0) {
    if (idleSinceMs == null) return 'idleCalm';
    const elapsed = nowMs - idleSinceMs;
    if (elapsed < IDLE_FRESH_MS) return 'idleFresh';
    if (elapsed < IDLE_CALM_MS) return 'idleSettling';
    return 'idleCalm';
  }
  if (tokensPerSec < STALLED_RATE_THRESHOLD) return 'stalled';
  if (targetTokensPerSec <= 0) return 'nearTarget';
  const ratio = tokensPerSec / targetTokensPerSec;
  if (ratio < 0.25) return 'low';
  if (ratio < 0.75) return 'belowTarget';
  if (ratio <= 1.25) return 'nearTarget';
  return 'aboveTarget';
}

/**
 * Where the rate sits against the target, in words that do not need colour:
 * the WebUI's glyph and word for the grade (Fleet-Summary.md § Vital signs).
 */
export type BurnPosition = 'idle' | 'stalled' | 'below' | 'on' | 'above' | 'untargeted';

export function burnPosition(grade: BurnGrade, hasTarget: boolean): BurnPosition {
  switch (grade) {
    case 'idleFresh':
    case 'idleSettling':
    case 'idleCalm':
      return 'idle';
    case 'stalled':
      return 'stalled';
    case 'low':
    case 'belowTarget':
      return 'below';
    case 'nearTarget':
      return hasTarget ? 'on' : 'untargeted';
    case 'aboveTarget':
      return 'above';
  }
}

/**
 * The semantic status tone of a grade (status-tone.ts's families): the tray's
 * hues mapped onto the WebUI tokens. Calm idle is neutral; fresh idle and a
 * stall are the attention states; below target (▼, far below or not) is a
 * warning, never the amber that means "waiting on you"; on target is healthy;
 * above is active (the tray's "celebratory" blue).
 */
export function burnTone(grade: BurnGrade): 'neutral' | 'error' | 'warning' | 'success' | 'active' {
  switch (grade) {
    case 'idleCalm':
      return 'neutral';
    case 'idleFresh':
    case 'stalled':
      return 'error';
    case 'idleSettling':
    case 'low':
    case 'belowTarget':
      return 'warning';
    case 'nearTarget':
      return 'success';
    case 'aboveTarget':
      return 'active';
  }
}

/** Compact tokens/s (1234 → "1.2k"): the tray tooltip's `formatRate`. */
export function formatRate(tokensPerSec: number): string {
  if (tokensPerSec < 1) return '0';
  if (tokensPerSec < 1000) return String(Math.round(tokensPerSec));
  return (tokensPerSec / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
}
