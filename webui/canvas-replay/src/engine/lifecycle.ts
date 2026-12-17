/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Deterministic dynamic session lifecycle state machine:
 *   - Pre-start (`t < started_at_ms`): hidden & excluded from hit-testing
 *   - Pop-in (`250 ms` spring curve: `scale 0.85 → 1.0`, `opacity 0 → 1`, zero overshoot > 1.02)
 *   - Active (`[started_at_ms, ended_at_ms]`): streaming real PTY frames
 *   - Linger (`ended_at_ms .. ended_at_ms + lingerMs`): frozen on final frame
 *   - Post-linger:
 *     - `endedMode = 'fade'`: `opacity 1 → 0`, `scale 1.0 → 0.90` over `300 ms`, then `gone`
 *     - `endedMode = 'tombstone'`: transitions to subtle `0.22` dimmed card
 *
 * Strictly a pure function of `(session, globalTimeMs, options)` so scrubbing
 * forward/backward and offline frame-stepping are 100% deterministic.
 *
 * Matches `specs/Infinite-Canvas-Session-Replay.md` §5.2, `ICSR-AREQ5`, `ICSR-AREQ6`.
 */

import type { SessionEntry } from '../codec/manifest';

export const DEFAULT_POP_IN_MS = 250;
export const DEFAULT_LINGER_MS = 3000;
export const DEFAULT_FADE_OUT_MS = 300;
export const DEFAULT_TOMBSTONE_OPACITY = 0.22;
export const DEFAULT_TOMBSTONE_SCALE = 0.92;

export type LifecyclePhase =
  | 'pre_start'
  | 'pop_in'
  | 'active'
  | 'linger'
  | 'fade_out'
  | 'tombstone'
  | 'gone';

export type EndedMode = 'fade' | 'tombstone';

export type SemanticPaneStatus =
  | 'running'
  | 'awaiting_input'
  | 'anti_halting'
  | 'anti_halting_recovered'
  | 'error'
  | 'completed';

export interface LifecycleOptions {
  /** Pop-in spring duration in ms (default: 250 ms). */
  popInDurationMs?: number;
  /** Linger window after `ended_at_ms` in ms (default: 3000 ms). */
  lingerDurationMs?: number;
  /** Fade-out / collapse duration after linger in ms (default: 300 ms). */
  fadeOutDurationMs?: number;
  /** Post-linger behavior: `'fade'` (default) or `'tombstone'`. */
  endedMode?: EndedMode;
  /**
   * Optional playback speed multiplier (> 0) used when `scaleDurationsBySpeed`
   * is `true` so animation durations stay constant in presentation time
   * (`elapsed_presentation = elapsed_replay / speed`). Default: `1.0`.
   */
  playbackSpeed?: number;
  /**
   * If true, converts replay-ms elapsed time to presentation-ms by dividing by
   * `clamp(playbackSpeed, 0.1, 500)`. Default: `false` (evaluated directly in
   * `globalTimeMs` units for pure replay-clock determinism).
   */
  scaleDurationsBySpeed?: boolean;
  /** Resting opacity in `'tombstone'` mode (default: 0.22). */
  tombstoneOpacity?: number;
  /** Resting scale in `'tombstone'` mode (default: 0.92). */
  tombstoneScale?: number;
  /** Window (ms) after an anti_halting_recovery event during which rim transitions crimson→emerald (default: 4000 ms). */
  antiHaltingWindowMs?: number;
  /** Window (ms) after an inbox_decision / overload_hold event showing amber rim (default: 5000 ms). */
  awaitingInputWindowMs?: number;
}

export interface SessionLifecycleState {
  readonly phase: LifecyclePhase;
  readonly visible: boolean;
  readonly interactive: boolean;
  readonly scale: number;
  readonly opacity: number;
  /** Normalized progress u ∈ [0, 1] within the active phase. */
  readonly phaseProgress: number;
  /** Effective timestamp (ms) to query terminal grid content (clamped to [started_at_ms, ended_at_ms]). */
  readonly effectiveContentTsMs: number;
  /** Semantic status rim state at `globalTimeMs`. */
  readonly status: SemanticPaneStatus;
  /** Transition progress [0, 1] from crimson (0) to emerald (1) during anti-halting recovery. */
  readonly antiHaltingRecoveryProgress: number;
}

/** Hermite smoothstep on [0, 1]. */
export function smoothstep01(u: number): number {
  const c = Math.min(1, Math.max(0, u));
  return c * c * (3 - 2 * c);
}

/**
 * Near-critically-damped spring curve mapping `u ∈ [0, 1] -> [0, ~1.01]`,
 * normalized so `springOutBack(0) === 0`, `springOutBack(1) === 1`, and
 * `0.85 + 0.15 * springOutBack(u) <= 1.02` everywhere (§5.2).
 */
export function springOutBack(u: number): number {
  if (u <= 0) return 0;
  if (u >= 1) return 1;
  // Underdamped harmonic oscillator with damping ratio zeta = 0.82, omega = 9.0:
  // Peak overshoot ≈ exp(-pi * 0.82 / sqrt(1 - 0.82^2)) ≈ 0.011 (< 1.2%),
  // so 0.85 + 0.15 * s(u) peaks at ~1.0017, strictly <= 1.02.
  const zeta = 0.82;
  const omega = 9.0;
  const omegaD = omega * Math.sqrt(1 - zeta * zeta);
  const evalRaw = (t: number): number =>
    1 -
    Math.exp(-zeta * omega * t) *
      (Math.cos(omegaD * t) + (zeta / Math.sqrt(1 - zeta * zeta)) * Math.sin(omegaD * t));

  const endVal = evalRaw(1);
  return evalRaw(u) / endVal;
}

/**
 * Determine semantic status rim state for `session` at `globalTimeMs` based on
 * lifecycle phase and correlated `session.events[]` (§2 ICSR-AREQ5).
 */
export function evaluateSemanticStatus(
  session: Pick<SessionEntry, 'started_at_ms' | 'ended_at_ms' | 'exit_status' | 'events'>,
  globalTimeMs: number,
  options: Pick<LifecycleOptions, 'antiHaltingWindowMs' | 'awaitingInputWindowMs'> = {},
): { status: SemanticPaneStatus; antiHaltingRecoveryProgress: number } {
  const antiHaltingWindowMs = options.antiHaltingWindowMs ?? 4000;
  const awaitingInputWindowMs = options.awaitingInputWindowMs ?? 5000;

  if (globalTimeMs > session.ended_at_ms) {
    return {
      status: session.exit_status === 'error' ? 'error' : 'completed',
      antiHaltingRecoveryProgress: 0,
    };
  }

  // Inspect latest relevant event at or before globalTimeMs.
  let latestEvent: SessionEntry['events'][number] | null = null;
  for (let i = 0; i < session.events.length; i++) {
    const ev = session.events[i]!;
    if (ev.ts_ms <= globalTimeMs) {
      if (!latestEvent || ev.ts_ms >= latestEvent.ts_ms) {
        latestEvent = ev;
      }
    }
  }

  if (latestEvent) {
    const dt = globalTimeMs - latestEvent.ts_ms;
    if (latestEvent.kind === 'anti_halting_recovery' && dt <= antiHaltingWindowMs) {
      const progress = Math.min(1, Math.max(0, dt / Math.max(1, antiHaltingWindowMs)));
      return {
        status: progress < 0.5 ? 'anti_halting' : 'anti_halting_recovered',
        antiHaltingRecoveryProgress: progress,
      };
    }
    if (
      (latestEvent.kind === 'inbox_decision' || latestEvent.kind === 'overload_hold') &&
      dt <= awaitingInputWindowMs
    ) {
      return { status: 'awaiting_input', antiHaltingRecoveryProgress: 0 };
    }
    if (
      (latestEvent.kind === 'error' || latestEvent.kind === 'test_fail') &&
      dt <= awaitingInputWindowMs
    ) {
      return { status: 'error', antiHaltingRecoveryProgress: 0 };
    }
  }

  return { status: 'running', antiHaltingRecoveryProgress: 0 };
}

/**
 * Pure deterministic evaluator of a session's visibility, scale, opacity,
 * lifecycle phase, effective content timestamp, and semantic rim status at
 * `globalTimeMs`.
 */
export function evaluateSessionLifecycle(
  session: Pick<SessionEntry, 'started_at_ms' | 'ended_at_ms' | 'exit_status' | 'events'>,
  globalTimeMs: number,
  options: LifecycleOptions = {},
): SessionLifecycleState {
  const popInDurationMs = Math.max(1, options.popInDurationMs ?? DEFAULT_POP_IN_MS);
  const lingerDurationMs = Math.max(0, options.lingerDurationMs ?? DEFAULT_LINGER_MS);
  const fadeOutDurationMs = Math.max(1, options.fadeOutDurationMs ?? DEFAULT_FADE_OUT_MS);
  const endedMode: EndedMode = options.endedMode ?? 'fade';
  const tombstoneOpacity = options.tombstoneOpacity ?? DEFAULT_TOMBSTONE_OPACITY;
  const tombstoneScale = options.tombstoneScale ?? DEFAULT_TOMBSTONE_SCALE;

  const speedScale = options.scaleDurationsBySpeed
    ? Math.min(500, Math.max(0.1, options.playbackSpeed ?? 1.0))
    : 1.0;

  // Before session start: hidden and non-interactive.
  if (globalTimeMs < session.started_at_ms) {
    return {
      phase: 'pre_start',
      visible: false,
      interactive: false,
      scale: 0.85,
      opacity: 0,
      phaseProgress: 0,
      effectiveContentTsMs: session.started_at_ms,
      status: 'running',
      antiHaltingRecoveryProgress: 0,
    };
  }

  const effectiveContentTsMs = Math.min(
    session.ended_at_ms,
    Math.max(session.started_at_ms, globalTimeMs),
  );
  const { status, antiHaltingRecoveryProgress } = evaluateSemanticStatus(
    session,
    globalTimeMs,
    options,
  );

  // Elapsed enter time in effective animation units.
  const elapsedEnterMs = (globalTimeMs - session.started_at_ms) / speedScale;
  const popInProgress = Math.min(1, Math.max(0, elapsedEnterMs / popInDurationMs));
  const popInScale = 0.85 + 0.15 * springOutBack(popInProgress);
  const popInOpacity = smoothstep01(popInProgress);

  // Active window: [started_at_ms, ended_at_ms]
  if (globalTimeMs <= session.ended_at_ms) {
    if (popInProgress < 1) {
      return {
        phase: 'pop_in',
        visible: true,
        interactive: true,
        scale: popInScale,
        opacity: popInOpacity,
        phaseProgress: popInProgress,
        effectiveContentTsMs,
        status,
        antiHaltingRecoveryProgress,
      };
    }
    return {
      phase: 'active',
      visible: true,
      interactive: true,
      scale: 1.0,
      opacity: 1.0,
      phaseProgress:
        session.ended_at_ms > session.started_at_ms
          ? (globalTimeMs - session.started_at_ms) / (session.ended_at_ms - session.started_at_ms)
          : 1,
      effectiveContentTsMs,
      status,
      antiHaltingRecoveryProgress,
    };
  }

  // Post-end: linger window -> collapse/fade or tombstone.
  const elapsedSinceEndMs = (globalTimeMs - session.ended_at_ms) / speedScale;
  if (elapsedSinceEndMs <= lingerDurationMs) {
    const lingerProgress =
      lingerDurationMs > 0 ? Math.min(1, elapsedSinceEndMs / lingerDurationMs) : 1;
    return {
      phase: 'linger',
      visible: true,
      interactive: true,
      scale: Math.min(1.0, popInScale),
      opacity: Math.min(1.0, popInOpacity),
      phaseProgress: lingerProgress,
      effectiveContentTsMs,
      status,
      antiHaltingRecoveryProgress,
    };
  }

  const elapsedExitMs = elapsedSinceEndMs - lingerDurationMs;
  const exitProgress = Math.min(1, Math.max(0, elapsedExitMs / fadeOutDurationMs));
  const easedExit = smoothstep01(exitProgress);

  if (endedMode === 'tombstone') {
    if (exitProgress < 1) {
      const scale = 1.0 - (1.0 - tombstoneScale) * easedExit;
      const opacity = 1.0 - (1.0 - tombstoneOpacity) * easedExit;
      return {
        phase: 'fade_out',
        visible: true,
        interactive: true,
        scale: Math.min(scale, popInScale),
        opacity: Math.min(opacity, popInOpacity),
        phaseProgress: exitProgress,
        effectiveContentTsMs,
        status,
        antiHaltingRecoveryProgress,
      };
    }
    return {
      phase: 'tombstone',
      visible: true,
      interactive: true,
      scale: tombstoneScale,
      opacity: tombstoneOpacity,
      phaseProgress: 1,
      effectiveContentTsMs,
      status,
      antiHaltingRecoveryProgress,
    };
  }

  // Default endedMode === 'fade'
  if (exitProgress < 1) {
    const scale = 1.0 - 0.1 * easedExit; // 1.0 -> 0.90
    const opacity = 1.0 - easedExit; // 1.0 -> 0.0
    return {
      phase: 'fade_out',
      visible: true,
      interactive: true,
      scale: Math.min(scale, popInScale),
      opacity: Math.min(opacity, popInOpacity),
      phaseProgress: exitProgress,
      effectiveContentTsMs,
      status,
      antiHaltingRecoveryProgress,
    };
  }

  return {
    phase: 'gone',
    visible: false,
    interactive: false,
    scale: 0.9,
    opacity: 0,
    phaseProgress: 1,
    effectiveContentTsMs,
    status,
    antiHaltingRecoveryProgress,
  };
}
