/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure deterministic data model for the interactive timeline scrubber HUD
 * (`ICSR-AREQ7`):
 *   - Aggregate fleet concurrency sparkline across time buckets
 *   - Milestone phase bands
 *   - Dead-air compression span bands
 *   - Semantic event pins (Inbox amber, Anti-Halting crimson/emerald, milestones, commits, errors)
 *   - Monospace timestamp and playback speed formatting helpers
 */

import type { ReplayManifest, SemanticEventKind, TimeRange } from '../codec/manifest';

export type TimelinePinCategory =
  | 'inbox'
  | 'anti_halting'
  | 'milestone'
  | 'error'
  | 'commit'
  | 'test_pass'
  | 'other';

export interface TimelineEventPin {
  readonly id: string;
  readonly tsMs: number;
  /** Normalized horizontal position in `[0, 1]`. */
  readonly fraction: number;
  readonly sessionId: string;
  readonly kind: SemanticEventKind;
  readonly category: TimelinePinCategory;
  readonly label: string;
  readonly severity: 'info' | 'warning' | 'error' | 'success';
  /** Primary pin color (Inbox = amber #F59E0B, Anti-Halting = crimson #EF4444, Milestone = cobalt #3B82F6). */
  readonly color: string;
  /** Optional secondary accent color (Anti-Halting recovery = emerald #10B981). */
  readonly secondaryColor?: string;
}

export interface ConcurrencySparkline {
  readonly bucketCount: number;
  readonly counts: readonly number[];
  readonly normalized: readonly number[];
  readonly maxConcurrency: number;
  readonly startMs: number;
  readonly endMs: number;
}

export interface TimelineMilestoneBand {
  readonly id: string;
  readonly title: string;
  readonly color: string;
  readonly startMs: number;
  readonly endMs: number;
  readonly startFrac: number;
  readonly endFrac: number;
}

export interface TimelineDeadAirBand {
  readonly startMs: number;
  readonly endMs: number;
  readonly startFrac: number;
  readonly endFrac: number;
  readonly suggestedSpeed: number;
}

export const PIN_COLORS = {
  inbox: '#F59E0B',
  antiHaltingPrimary: '#EF4444',
  antiHaltingRecovery: '#10B981',
  milestone: '#3B82F6',
  error: '#F43F5E',
  commit: '#A855F7',
  testPass: '#10B981',
  other: '#94A3B8',
} as const;

export function globalTimeMsToFraction(tsMs: number, timeRange: TimeRange): number {
  const dur = Math.max(0, timeRange.end_ms - timeRange.start_ms);
  if (dur <= 0) return 0;
  return Math.min(1, Math.max(0, (tsMs - timeRange.start_ms) / dur));
}

export function fractionToGlobalTimeMs(fraction: number, timeRange: TimeRange): number {
  const clamped = Math.min(1, Math.max(0, Number.isFinite(fraction) ? fraction : 0));
  const dur = Math.max(0, timeRange.end_ms - timeRange.start_ms);
  return timeRange.start_ms + clamped * dur;
}

/**
 * Compute aggregate active session concurrency across `bucketCount` evenly
 * spaced buckets spanning `[manifest.time_range.start_ms, manifest.time_range.end_ms]`.
 */
export function computeConcurrencySparkline(
  manifest: ReplayManifest,
  bucketCount = 160,
): ConcurrencySparkline {
  const safeBuckets = Math.max(1, Math.floor(bucketCount));
  const startMs = manifest.time_range.start_ms;
  const endMs = manifest.time_range.end_ms;
  const dur = Math.max(0, endMs - startMs);
  const counts = new Array<number>(safeBuckets).fill(0);

  if (dur === 0) {
    const active = manifest.sessions.length;
    counts.fill(active);
    return {
      bucketCount: safeBuckets,
      counts,
      normalized: counts.map(() => (active > 0 ? 1 : 0)),
      maxConcurrency: active,
      startMs,
      endMs,
    };
  }

  // Sweep-line bucket increment via difference array: O(S + B) for 250+ sessions.
  const diff = new Int32Array(safeBuckets + 1);
  for (const s of manifest.sessions) {
    if (s.ended_at_ms < startMs || s.started_at_ms > endMs) continue;
    const startFrac = (Math.max(startMs, s.started_at_ms) - startMs) / dur;
    const endFrac = (Math.min(endMs, s.ended_at_ms) - startMs) / dur;
    const b0 = Math.min(safeBuckets - 1, Math.max(0, Math.floor(startFrac * safeBuckets)));
    const b1 = Math.min(safeBuckets - 1, Math.max(b0, Math.floor(endFrac * (safeBuckets - 1e-9))));
    diff[b0] = (diff[b0] ?? 0) + 1;
    diff[b1 + 1] = (diff[b1 + 1] ?? 0) - 1;
  }

  let running = 0;
  let maxConcurrency = 0;
  for (let i = 0; i < safeBuckets; i++) {
    running += diff[i] ?? 0;
    counts[i] = running;
    if (running > maxConcurrency) maxConcurrency = running;
  }

  const normalized = counts.map(c => (maxConcurrency > 0 ? c / maxConcurrency : 0));
  return {
    bucketCount: safeBuckets,
    counts,
    normalized,
    maxConcurrency,
    startMs,
    endMs,
  };
}

/** Build an SVG area-fill `<path d="...">` string for a concurrency sparkline. */
export function buildSparklineSvgPath(
  sparkline: ConcurrencySparkline,
  width: number,
  height: number,
): string {
  const n = sparkline.normalized.length;
  if (n === 0 || width <= 0 || height <= 0) return '';
  if (n === 1) {
    const y = height * (1 - (sparkline.normalized[0] ?? 0));
    return `M 0 ${height.toFixed(2)} L 0 ${y.toFixed(2)} L ${width.toFixed(2)} ${y.toFixed(2)} L ${width.toFixed(2)} ${height.toFixed(2)} Z`;
  }

  const parts: string[] = [`M 0 ${height.toFixed(2)}`];
  for (let i = 0; i < n; i++) {
    const x = (i / (n - 1)) * width;
    const y = height - (sparkline.normalized[i] ?? 0) * (height - 2);
    parts.push(`L ${x.toFixed(2)} ${y.toFixed(2)}`);
  }
  parts.push(`L ${width.toFixed(2)} ${height.toFixed(2)} Z`);
  return parts.join(' ');
}

/** Compute normalized milestone phase bands for the scrubber background. */
export function computeMilestoneBands(manifest: ReplayManifest): TimelineMilestoneBand[] {
  return manifest.milestones
    .map(m => ({
      id: m.id,
      title: m.title,
      color: m.color,
      startMs: m.start_ms,
      endMs: m.end_ms,
      startFrac: globalTimeMsToFraction(m.start_ms, manifest.time_range),
      endFrac: globalTimeMsToFraction(m.end_ms, manifest.time_range),
    }))
    .sort((a, b) => a.startMs - b.startMs || a.id.localeCompare(b.id));
}

/** Compute normalized dead-air compression bands for the scrubber track. */
export function extractDeadAirBands(manifest: ReplayManifest): TimelineDeadAirBand[] {
  return manifest.dead_air_spans
    .filter(s => s.end_ms > s.start_ms)
    .map(s => ({
      startMs: s.start_ms,
      endMs: s.end_ms,
      startFrac: globalTimeMsToFraction(s.start_ms, manifest.time_range),
      endFrac: globalTimeMsToFraction(s.end_ms, manifest.time_range),
      suggestedSpeed: s.suggested_speed,
    }))
    .sort((a, b) => a.startMs - b.startMs);
}

/** Classify a semantic event kind into pin category and visual colors. */
export function classifyEventPin(kind: SemanticEventKind): {
  category: TimelinePinCategory;
  color: string;
  secondaryColor?: string;
} {
  switch (kind) {
    case 'inbox_decision':
    case 'overload_hold':
      return { category: 'inbox', color: PIN_COLORS.inbox };
    case 'anti_halting_recovery':
      return {
        category: 'anti_halting',
        color: PIN_COLORS.antiHaltingPrimary,
        secondaryColor: PIN_COLORS.antiHaltingRecovery,
      };
    case 'milestone_done':
      return { category: 'milestone', color: PIN_COLORS.milestone };
    case 'error':
    case 'test_fail':
      return { category: 'error', color: PIN_COLORS.error };
    case 'commit':
      return { category: 'commit', color: PIN_COLORS.commit };
    case 'test_pass':
      return { category: 'test_pass', color: PIN_COLORS.testPass };
    default:
      return { category: 'other', color: PIN_COLORS.other };
  }
}

/**
 * Extract all clickable timeline event pins from session events and manifest
 * bookmarks in deterministic chronological order.
 */
export function extractTimelinePins(manifest: ReplayManifest): TimelineEventPin[] {
  const pins: TimelineEventPin[] = [];

  for (const session of manifest.sessions) {
    for (let i = 0; i < session.events.length; i++) {
      const ev = session.events[i]!;
      const classified = classifyEventPin(ev.kind);
      pins.push({
        id: `${session.session_id}:ev:${i}`,
        tsMs: ev.ts_ms,
        fraction: globalTimeMsToFraction(ev.ts_ms, manifest.time_range),
        sessionId: session.session_id,
        kind: ev.kind,
        category: classified.category,
        label: ev.label,
        severity: ev.severity,
        color: classified.color,
        ...(classified.secondaryColor ? { secondaryColor: classified.secondaryColor } : {}),
      });
    }
  }

  for (const bm of manifest.bookmarks) {
    const kind: SemanticEventKind =
      bm.category === 'anti_halting'
        ? 'anti_halting_recovery'
        : bm.category === 'inbox'
          ? 'inbox_decision'
          : bm.category === 'milestone'
            ? 'milestone_done'
            : bm.category;
    const classified = classifyEventPin(kind);
    pins.push({
      id: `bm:${bm.id}`,
      tsMs: bm.ts_ms,
      fraction: globalTimeMsToFraction(bm.ts_ms, manifest.time_range),
      sessionId: bm.session_id,
      kind,
      category: classified.category,
      label: bm.title,
      severity: classified.category === 'anti_halting' ? 'warning' : 'info',
      color: classified.color,
      ...(classified.secondaryColor ? { secondaryColor: classified.secondaryColor } : {}),
    });
  }

  pins.sort((a, b) => a.tsMs - b.tsMs || a.id.localeCompare(b.id));
  return pins;
}

/** Format elapsed replay time relative to `startMs` as `MM:SS.d` or `HH:MM:SS`. */
export function formatReplayTimestamp(globalTimeMs: number, startMs: number): string {
  const elapsedMs = Math.max(0, globalTimeMs - startMs);
  const totalSec = elapsedMs / 1000;
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = Math.floor(totalSec % 60);
  const tenths = Math.floor((elapsedMs % 1000) / 100);

  if (hours > 0) {
    return `${String(hours).padStart(2, '0')}:${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
  }
  return `${String(mins).padStart(2, '0')}:${String(secs).padStart(2, '0')}.${tenths}`;
}

/** Format a playback speed multiplier cleanly (e.g. `0.25×`, `1×`, `25×`, `142.5×`). */
export function formatSpeedLabel(speed: number): string {
  if (!Number.isFinite(speed)) return '1×';
  if (Math.abs(speed - Math.round(speed)) < 0.01) {
    return `${Math.round(speed)}×`;
  }
  if (speed < 1) {
    return `${Number(speed.toFixed(2))}×`;
  }
  return `${Number(speed.toFixed(1))}×`;
}
