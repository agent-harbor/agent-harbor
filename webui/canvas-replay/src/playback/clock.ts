/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unified global timeline clock driving interactive playback across all
 * sessions (`ICSR-AREQ7`):
 *   - Preset speeds (`0.25×`, `1×`, `5×`, `25×`, `100×`, `300×`)
 *   - Continuous logarithmic speed slider (`0.1×` to `500×`)
 *   - Exact piecewise dead-air auto-acceleration without boundary overshoot
 *   - Clamping / looping, frame-quantum stepping, and semantic event stepping
 */

import type { DeadAirSpan, ReplayManifest } from '../codec/manifest';

export const SPEED_PRESETS = [0.25, 1, 5, 25, 100, 300] as const;
export type SpeedPreset = (typeof SPEED_PRESETS)[number];

export const MIN_CONTINUOUS_SPEED = 0.1;
export const MAX_CONTINUOUS_SPEED = 500;
export const DEFAULT_FRAME_QUANTUM_MS = 16;

export interface NormalizedDeadAirSpan {
  readonly start_ms: number;
  readonly end_ms: number;
  readonly suggested_speed: number;
}

export interface ClockSnapshot {
  readonly globalTimeMs: number;
  readonly startMs: number;
  readonly endMs: number;
  readonly durationMs: number;
  readonly elapsedMs: number;
  /** Normalized timeline progress in `[0, 1]`. */
  readonly progress: number;
  readonly playing: boolean;
  readonly userSpeed: number;
  readonly effectiveSpeed: number;
  readonly inDeadAir: boolean;
  readonly activeDeadAirSpan: NormalizedDeadAirSpan | null;
  readonly compressDeadAir: boolean;
  readonly loop: boolean;
  readonly atStart: boolean;
  readonly atEnd: boolean;
}

export interface GlobalTimelineClockOptions {
  startMs: number;
  endMs: number;
  initialTimeMs?: number;
  initialSpeed?: number;
  playing?: boolean;
  loop?: boolean;
  compressDeadAir?: boolean;
  frameQuantumMs?: number;
  deadAirSpans?: readonly DeadAirSpan[];
  eventTimestampsMs?: readonly number[];
}

export type ClockListener = (snapshot: ClockSnapshot) => void;

/** Clamp a playback speed multiplier into `[MIN_CONTINUOUS_SPEED, MAX_CONTINUOUS_SPEED]`. */
export function clampPlaybackSpeed(speed: number): number {
  if (!Number.isFinite(speed) || speed <= 0) return 1;
  return Math.min(MAX_CONTINUOUS_SPEED, Math.max(MIN_CONTINUOUS_SPEED, speed));
}

/**
 * Map a continuous playback speed in `[minSpeed, maxSpeed]` to a normalized
 * logarithmic slider position in `[0, 1]`.
 */
export function speedToLogSlider(
  speed: number,
  minSpeed = MIN_CONTINUOUS_SPEED,
  maxSpeed = MAX_CONTINUOUS_SPEED,
): number {
  const safeMin = Math.max(1e-6, minSpeed);
  const safeMax = Math.max(safeMin * 1.0001, maxSpeed);
  const clamped = Math.min(safeMax, Math.max(safeMin, speed));
  return Math.log(clamped / safeMin) / Math.log(safeMax / safeMin);
}

/**
 * Map a normalized logarithmic slider position in `[0, 1]` back to a playback
 * speed in `[minSpeed, maxSpeed]`. Exact inverse of `speedToLogSlider`.
 */
export function logSliderToSpeed(
  sliderPos: number,
  minSpeed = MIN_CONTINUOUS_SPEED,
  maxSpeed = MAX_CONTINUOUS_SPEED,
): number {
  const safeMin = Math.max(1e-6, minSpeed);
  const safeMax = Math.max(safeMin * 1.0001, maxSpeed);
  const u = Math.min(1, Math.max(0, Number.isFinite(sliderPos) ? sliderPos : 0));
  return safeMin * Math.pow(safeMax / safeMin, u);
}

/**
 * Sort, clamp, and coalesce overlapping dead-air spans deterministically.
 */
export function normalizeDeadAirSpans(
  spans: readonly DeadAirSpan[],
  startMs: number,
  endMs: number,
): NormalizedDeadAirSpan[] {
  const filtered: NormalizedDeadAirSpan[] = [];
  for (const s of spans) {
    if (!Number.isFinite(s.start_ms) || !Number.isFinite(s.end_ms)) continue;
    const clampedStart = Math.max(startMs, s.start_ms);
    const clampedEnd = Math.min(endMs, s.end_ms);
    if (clampedEnd <= clampedStart) continue;
    filtered.push({
      start_ms: clampedStart,
      end_ms: clampedEnd,
      suggested_speed: clampPlaybackSpeed(s.suggested_speed),
    });
  }

  filtered.sort((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);

  const merged: NormalizedDeadAirSpan[] = [];
  for (const span of filtered) {
    const prev = merged[merged.length - 1];
    if (!prev || span.start_ms >= prev.end_ms) {
      merged.push(span);
    } else if (span.end_ms > prev.end_ms) {
      merged[merged.length - 1] = {
        start_ms: prev.start_ms,
        end_ms: span.end_ms,
        suggested_speed: Math.max(prev.suggested_speed, span.suggested_speed),
      };
    } else {
      merged[merged.length - 1] = {
        start_ms: prev.start_ms,
        end_ms: prev.end_ms,
        suggested_speed: Math.max(prev.suggested_speed, span.suggested_speed),
      };
    }
  }

  return merged;
}

/**
 * Extract sorted unique semantic event timestamps across all sessions and
 * bookmarks in a `ReplayManifest`.
 */
export function collectManifestEventTimestamps(manifest: ReplayManifest): number[] {
  const unique = new Set<number>();
  for (const session of manifest.sessions) {
    for (const ev of session.events) {
      unique.add(ev.ts_ms);
    }
  }
  for (const bm of manifest.bookmarks) {
    unique.add(bm.ts_ms);
  }
  return Array.from(unique).sort((a, b) => a - b);
}

/**
 * Pure piecewise integration of wall-clock `frameDtMs` over `[startMs, endMs]`
 * honoring `deadAirSpans` when `compressDeadAir` is enabled. Splitting steps at
 * dead-air span boundaries guarantees zero overshoot out of a fast dead-air
 * span into active session output.
 */
export function advanceGlobalTime(params: {
  currentMs: number;
  frameDtMs: number;
  userSpeed: number;
  startMs: number;
  endMs: number;
  loop: boolean;
  compressDeadAir: boolean;
  deadAirSpans: readonly NormalizedDeadAirSpan[];
}): { globalTimeMs: number; reachedEnd: boolean; looped: boolean } {
  const { startMs, endMs, loop, compressDeadAir, deadAirSpans } = params;
  const userSpeed = clampPlaybackSpeed(params.userSpeed);
  let t = Math.min(endMs, Math.max(startMs, params.currentMs));
  let remainingFrameMs = params.frameDtMs;

  if (!Number.isFinite(remainingFrameMs) || remainingFrameMs <= 0 || endMs <= startMs) {
    return { globalTimeMs: t, reachedEnd: t >= endMs, looped: false };
  }

  let reachedEnd = false;
  let looped = false;
  const maxIterations = Math.max(32, (deadAirSpans.length + 2) * 8);

  for (let iter = 0; iter < maxIterations && remainingFrameMs > 1e-12; iter++) {
    if (t >= endMs) {
      if (loop) {
        t = startMs;
        looped = true;
      } else {
        reachedEnd = true;
        break;
      }
    }

    let effSpeed = userSpeed;
    let nextBoundary = endMs;

    if (compressDeadAir && deadAirSpans.length > 0) {
      let activeSpan: NormalizedDeadAirSpan | null = null;
      let nextSpan: NormalizedDeadAirSpan | null = null;
      for (let i = 0; i < deadAirSpans.length; i++) {
        const s = deadAirSpans[i]!;
        if (t >= s.start_ms && t < s.end_ms) {
          activeSpan = s;
          break;
        }
        if (s.start_ms > t) {
          nextSpan = s;
          break;
        }
      }

      if (activeSpan) {
        effSpeed = Math.max(userSpeed, activeSpan.suggested_speed);
        nextBoundary = Math.min(endMs, activeSpan.end_ms);
      } else if (nextSpan) {
        nextBoundary = Math.min(endMs, nextSpan.start_ms);
      }
    }

    const distMs = Math.max(0, nextBoundary - t);
    const frameNeededMs = distMs / effSpeed;

    if (remainingFrameMs >= frameNeededMs - 1e-12) {
      t = nextBoundary;
      remainingFrameMs = Math.max(0, remainingFrameMs - frameNeededMs);
      if (t >= endMs) {
        if (loop) {
          t = startMs;
          looped = true;
        } else {
          t = endMs;
          reachedEnd = true;
          break;
        }
      }
    } else {
      t += remainingFrameMs * effSpeed;
      remainingFrameMs = 0;
    }
  }

  return {
    globalTimeMs: Math.min(endMs, Math.max(startMs, t)),
    reachedEnd,
    looped,
  };
}

/**
 * Authoritative global timeline controller driving interactive multi-session
 * replay (`ICSR-AREQ7`).
 */
export class GlobalTimelineClock {
  readonly startMs: number;
  readonly endMs: number;
  readonly durationMs: number;
  readonly frameQuantumMs: number;

  private globalTimeMs: number;
  private playing: boolean;
  private userSpeed: number;
  private loop: boolean;
  private compressDeadAir: boolean;
  private deadAirSpans: NormalizedDeadAirSpan[];
  private eventTimestampsMs: number[];
  private readonly listeners = new Set<ClockListener>();

  constructor(options: GlobalTimelineClockOptions) {
    this.startMs = options.startMs;
    this.endMs = Math.max(options.startMs, options.endMs);
    this.durationMs = this.endMs - this.startMs;
    this.frameQuantumMs = Math.max(1, options.frameQuantumMs ?? DEFAULT_FRAME_QUANTUM_MS);
    this.globalTimeMs = this.clampTime(options.initialTimeMs ?? this.startMs);
    this.userSpeed = clampPlaybackSpeed(options.initialSpeed ?? 1);
    this.playing = options.playing ?? false;
    this.loop = options.loop ?? false;
    this.compressDeadAir = options.compressDeadAir ?? false;
    this.deadAirSpans = normalizeDeadAirSpans(options.deadAirSpans ?? [], this.startMs, this.endMs);
    this.eventTimestampsMs = (options.eventTimestampsMs ?? [])
      .filter(ts => Number.isFinite(ts) && ts >= this.startMs && ts <= this.endMs)
      .slice()
      .sort((a, b) => a - b);
  }

  /** Convenience factory bound directly to a parsed `ReplayManifest`. */
  static fromManifest(
    manifest: ReplayManifest,
    overrides: Partial<
      Omit<GlobalTimelineClockOptions, 'startMs' | 'endMs' | 'deadAirSpans' | 'eventTimestampsMs'>
    > = {},
  ): GlobalTimelineClock {
    return new GlobalTimelineClock({
      startMs: manifest.time_range.start_ms,
      endMs: manifest.time_range.end_ms,
      deadAirSpans: manifest.dead_air_spans,
      eventTimestampsMs: collectManifestEventTimestamps(manifest),
      ...overrides,
    });
  }

  private clampTime(tsMs: number): number {
    if (!Number.isFinite(tsMs)) return this.startMs;
    return Math.min(this.endMs, Math.max(this.startMs, tsMs));
  }

  private emit(): void {
    if (this.listeners.size === 0) return;
    const snap = this.getSnapshot();
    for (const listener of this.listeners) {
      listener(snap);
    }
  }

  subscribe(listener: ClockListener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  getTimeMs(): number {
    return this.globalTimeMs;
  }

  isPlaying(): boolean {
    return this.playing;
  }

  getSpeed(): number {
    return this.userSpeed;
  }

  isLoopEnabled(): boolean {
    return this.loop;
  }

  isCompressDeadAirEnabled(): boolean {
    return this.compressDeadAir;
  }

  getDeadAirSpans(): readonly NormalizedDeadAirSpan[] {
    return this.deadAirSpans;
  }

  getActiveDeadAirSpan(atMs = this.globalTimeMs): NormalizedDeadAirSpan | null {
    for (let i = 0; i < this.deadAirSpans.length; i++) {
      const span = this.deadAirSpans[i]!;
      if (atMs >= span.start_ms && atMs < span.end_ms) {
        return span;
      }
    }
    return null;
  }

  getEffectiveSpeed(atMs = this.globalTimeMs): number {
    if (this.compressDeadAir) {
      const span = this.getActiveDeadAirSpan(atMs);
      if (span) {
        return Math.max(this.userSpeed, span.suggested_speed);
      }
    }
    return this.userSpeed;
  }

  getSnapshot(): ClockSnapshot {
    const activeDeadAirSpan = this.getActiveDeadAirSpan(this.globalTimeMs);
    const inDeadAir = activeDeadAirSpan !== null;
    const effectiveSpeed =
      this.compressDeadAir && activeDeadAirSpan
        ? Math.max(this.userSpeed, activeDeadAirSpan.suggested_speed)
        : this.userSpeed;
    const elapsedMs = this.globalTimeMs - this.startMs;
    const progress = this.durationMs > 0 ? elapsedMs / this.durationMs : 0;

    return {
      globalTimeMs: this.globalTimeMs,
      startMs: this.startMs,
      endMs: this.endMs,
      durationMs: this.durationMs,
      elapsedMs,
      progress,
      playing: this.playing,
      userSpeed: this.userSpeed,
      effectiveSpeed,
      inDeadAir,
      activeDeadAirSpan,
      compressDeadAir: this.compressDeadAir,
      loop: this.loop,
      atStart: this.globalTimeMs <= this.startMs,
      atEnd: this.globalTimeMs >= this.endMs,
    };
  }

  play(): void {
    if (this.globalTimeMs >= this.endMs && this.durationMs > 0) {
      this.globalTimeMs = this.startMs;
    }
    if (!this.playing) {
      this.playing = true;
      this.emit();
    }
  }

  pause(): void {
    if (this.playing) {
      this.playing = false;
      this.emit();
    }
  }

  togglePlay(): boolean {
    if (this.playing) {
      this.pause();
    } else {
      this.play();
    }
    return this.playing;
  }

  setSpeed(speed: number): number {
    const clamped = clampPlaybackSpeed(speed);
    if (clamped !== this.userSpeed) {
      this.userSpeed = clamped;
      this.emit();
    }
    return this.userSpeed;
  }

  setSpeedFromLogSlider(sliderPos: number): number {
    return this.setSpeed(logSliderToSpeed(sliderPos));
  }

  getSpeedLogSlider(): number {
    return speedToLogSlider(this.userSpeed);
  }

  /** Step playback speed up to the next higher preset in `SPEED_PRESETS`. */
  stepSpeedUp(): number {
    for (let i = 0; i < SPEED_PRESETS.length; i++) {
      const preset = SPEED_PRESETS[i]!;
      if (preset > this.userSpeed + 1e-9) {
        return this.setSpeed(preset);
      }
    }
    return this.setSpeed(SPEED_PRESETS[SPEED_PRESETS.length - 1]!);
  }

  /** Step playback speed down to the next lower preset in `SPEED_PRESETS`. */
  stepSpeedDown(): number {
    for (let i = SPEED_PRESETS.length - 1; i >= 0; i--) {
      const preset = SPEED_PRESETS[i]!;
      if (preset < this.userSpeed - 1e-9) {
        return this.setSpeed(preset);
      }
    }
    return this.setSpeed(SPEED_PRESETS[0]!);
  }

  setLoop(enabled: boolean): void {
    if (this.loop !== enabled) {
      this.loop = enabled;
      this.emit();
    }
  }

  setCompressDeadAir(enabled: boolean): void {
    if (this.compressDeadAir !== enabled) {
      this.compressDeadAir = enabled;
      this.emit();
    }
  }

  toggleCompressDeadAir(): boolean {
    this.setCompressDeadAir(!this.compressDeadAir);
    return this.compressDeadAir;
  }

  setDeadAirSpans(spans: readonly DeadAirSpan[]): void {
    this.deadAirSpans = normalizeDeadAirSpans(spans, this.startMs, this.endMs);
    this.emit();
  }

  setEventTimestamps(timestampsMs: readonly number[]): void {
    this.eventTimestampsMs = timestampsMs
      .filter(ts => Number.isFinite(ts) && ts >= this.startMs && ts <= this.endMs)
      .slice()
      .sort((a, b) => a - b);
  }

  seek(globalTimeMs: number): number {
    const next = this.clampTime(globalTimeMs);
    if (next !== this.globalTimeMs) {
      this.globalTimeMs = next;
      this.emit();
    }
    return this.globalTimeMs;
  }

  seekProgress(progress: number): number {
    const clamped = Math.min(1, Math.max(0, Number.isFinite(progress) ? progress : 0));
    return this.seek(this.startMs + clamped * this.durationMs);
  }

  seekRelative(deltaMs: number): number {
    return this.seek(this.globalTimeMs + deltaMs);
  }

  /** Step forward by `count` frame quanta (pauses playback if running). */
  stepFrameForward(count = 1): number {
    this.playing = false;
    const next = this.clampTime(this.globalTimeMs + Math.max(1, count) * this.frameQuantumMs);
    this.globalTimeMs = next;
    this.emit();
    return next;
  }

  /** Step backward by `count` frame quanta (pauses playback if running). */
  stepFrameBackward(count = 1): number {
    this.playing = false;
    const next = this.clampTime(this.globalTimeMs - Math.max(1, count) * this.frameQuantumMs);
    this.globalTimeMs = next;
    this.emit();
    return next;
  }

  /** Jump to the next semantic event timestamp strictly after `globalTimeMs`. */
  stepEventForward(events: readonly number[] = this.eventTimestampsMs): number | null {
    for (let i = 0; i < events.length; i++) {
      const ts = events[i]!;
      if (ts > this.globalTimeMs + 1e-6) {
        this.seek(ts);
        return this.globalTimeMs;
      }
    }
    return null;
  }

  /** Jump to the previous semantic event timestamp strictly before `globalTimeMs`. */
  stepEventBackward(events: readonly number[] = this.eventTimestampsMs): number | null {
    for (let i = events.length - 1; i >= 0; i--) {
      const ts = events[i]!;
      if (ts < this.globalTimeMs - 1e-6) {
        this.seek(ts);
        return this.globalTimeMs;
      }
    }
    return null;
  }

  /**
   * Advance the global clock by wall-clock `frameDtMs` when playing.
   * Returns the updated immutable `ClockSnapshot`.
   */
  tick(frameDtMs: number): ClockSnapshot {
    if (!this.playing || frameDtMs <= 0 || this.durationMs <= 0) {
      return this.getSnapshot();
    }

    const res = advanceGlobalTime({
      currentMs: this.globalTimeMs,
      frameDtMs,
      userSpeed: this.userSpeed,
      startMs: this.startMs,
      endMs: this.endMs,
      loop: this.loop,
      compressDeadAir: this.compressDeadAir,
      deadAirSpans: this.deadAirSpans,
    });

    const changed = res.globalTimeMs !== this.globalTimeMs || res.reachedEnd;
    this.globalTimeMs = res.globalTimeMs;
    if (res.reachedEnd && !this.loop) {
      this.playing = false;
    }

    const snapshot = this.getSnapshot();
    if (changed) {
      for (const listener of this.listeners) {
        listener(snapshot);
      }
    }
    return snapshot;
  }
}
