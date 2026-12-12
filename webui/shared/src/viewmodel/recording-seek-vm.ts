/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M16: follower **seek control** + moment↔AgentHarborFS-snapshot
 * correlation ViewModel for the read-only WebUI viewer.
 *
 * Pure, framework-agnostic mapping/resolution helpers that bring the read-only
 * WebUI viewer to parity with the native follower viewer
 * (`SessionViewerViewModel::resolve_fs_snapshot_for_moment` /
 * `current_fs_snapshot_id`, see `crates/ah-tui/src/view_model/session_viewer_model.rs`):
 *
 *   - map the M13 `RecordingMomentIndex` onto the task page's activity strip
 *     (`ActivityStrip`), and find the moment a seek to a time lands on, and
 *   - resolve the AgentHarborFS filesystem snapshot a follower should browse/diff for
 *     a scrubbed moment — exact PTY-anchor correlation first, otherwise the
 *     nearest by |anchor byte| then |timestamp|.
 *
 * The View (`SharedSessionTimeline`) owns the reactive signals; these functions
 * stay pure so they can be tested without a browser or a live server.
 */

import type { ActivityEvent, IdleSpan } from './activity-strip-vm.js';
import type {
  RecordingMoment,
  RecordingMomentIndex,
  RecordingSeekResponse,
} from '../lib/recording-api.js';
import { format, t } from '../l10n';

const NS_PER_MS = 1_000_000;

/** Nanoseconds since the UNIX epoch, in milliseconds. */
export function tsNsToMs(tsNs: number): number {
  return Math.round(tsNs / NS_PER_MS);
}

/** What the activity strip (`ActivityStrip`, TDP-AREQ7) draws for a recording. */
export interface RecordingStrip {
  startMs: number;
  endMs: number;
  /** The recording has no idle model: none. */
  idleSpans: IdleSpan[];
  /** One `moment` tick per recorded moment (a click seeks to it). */
  events: ActivityEvent[];
}

/**
 * Map an M13 moment index onto the task page's activity strip: the span from
 * the first moment to the last, one moment tick each. A moment's FS
 * correlation is NOT passed as its `snapshotId`: on the strip that offers
 * "Fork here", and the read-only viewer starts no branch. Null when the
 * recording has no moment.
 */
export function momentIndexToStrip(index: RecordingMomentIndex): RecordingStrip | null {
  const first = index.moments[0];
  const last = index.moments[index.moments.length - 1];
  if (!first || !last) return null;
  return {
    startMs: tsNsToMs(first.tsNs),
    endMs: tsNsToMs(last.tsNs),
    idleSpans: [],
    events: index.moments.map(m => ({
      id: `moment-${m.id}`,
      kind: 'moment',
      tMs: tsNsToMs(m.tsNs),
      label: m.label && m.label.length > 0 ? m.label : unnamedMomentLabel(m.index),
      momentId: m.id,
    })),
  };
}

/** The label of a moment the recording did not name: "Moment 3" (1-based). */
function unnamedMomentLabel(index: number): string {
  // A string, so a long recording reads "Moment 1234" as before, without
  // number grouping.
  const momentNumber = String(index + 1);
  return format(
    t({
      comment: 'momentNumber: the 1-based position of a recorded moment',
    })`Moment ${momentNumber}`,
  );
}

/**
 * The moment a seek to `ms` lands on: the last moment at or before it, the
 * first when `ms` precedes them all. Undefined for an empty recording.
 */
export function momentAt(
  moments: readonly RecordingMoment[],
  ms: number,
): RecordingMoment | undefined {
  let found = moments[0];
  for (const moment of moments) {
    if (tsNsToMs(moment.tsNs) <= ms) found = moment;
    else break;
  }
  return found;
}

/**
 * Resolve the AgentHarborFS filesystem-snapshot id a follower should browse/diff for
 * `target` (Session-Sharing M16). Mirrors the native viewer:
 *   1. an exact PTY-anchor correlation wins;
 *   2. otherwise the nearest correlated moment by |anchor byte|, breaking ties
 *      by |timestamp|.
 * Returns `undefined` when no moment carries an FS correlation at all.
 */
export function resolveFsSnapshotForMoment(
  moments: readonly RecordingMoment[],
  target: RecordingMoment,
): string | undefined {
  const correlated = moments.filter(
    (m): m is RecordingMoment & { fsSnapshotId: string } => m.fsSnapshotId !== undefined,
  );
  if (correlated.length === 0) return undefined;

  const exact = correlated.find(m => m.anchorByte === target.anchorByte);
  if (exact) return exact.fsSnapshotId;

  let best = correlated[0]!;
  let bestAnchor = Math.abs(best.anchorByte - target.anchorByte);
  let bestTs = Math.abs(best.tsNs - target.tsNs);
  for (const c of correlated) {
    const anchorDiff = Math.abs(c.anchorByte - target.anchorByte);
    const tsDiff = Math.abs(c.tsNs - target.tsNs);
    if (anchorDiff < bestAnchor || (anchorDiff === bestAnchor && tsDiff < bestTs)) {
      best = c;
      bestAnchor = anchorDiff;
      bestTs = tsDiff;
    }
  }
  return best.fsSnapshotId;
}

/**
 * The correlated snapshot to diff `target`'s resolved snapshot against: the
 * newest correlated moment strictly before `target` (by index). `undefined`
 * when `target` is the first correlation, so the caller can diff against the
 * session base instead.
 */
export function resolveFsDiffBaseForMoment(
  moments: readonly RecordingMoment[],
  target: RecordingMoment,
): string | undefined {
  let base: string | undefined;
  for (const m of moments) {
    if (m.index >= target.index) break;
    if (m.fsSnapshotId !== undefined) base = m.fsSnapshotId;
  }
  return base;
}

/** The read-only viewer state produced by landing on a seeked moment. */
export interface SeekResult {
  /** Rendered plain-text grid lines (empty when the server returned none). */
  grid: string[];
  cols: number;
  rows: number;
  anchorByte: number;
  /** The moment now highlighted on the scrubber. */
  currentMomentId?: string;
  /** The AgentHarborFS snapshot a follower can browse/diff at this moment, if any. */
  fsSnapshotId?: string;
  /** The correlated snapshot to diff against (the previous correlation), if any. */
  fsDiffBase?: string;
}

/**
 * Fold a seek RPC response into the read-only viewer state, resolving the FS
 * correlation for the returned moment against the full moment list.
 */
export function applySeekResponse(
  response: RecordingSeekResponse,
  moments: readonly RecordingMoment[],
): SeekResult {
  const moment = response.moment;
  const result: SeekResult = {
    grid: response.grid ?? [],
    cols: response.cols,
    rows: response.rows,
    anchorByte: response.anchorByte,
  };
  if (moment) {
    result.currentMomentId = moment.id;
    const fsSnapshotId = resolveFsSnapshotForMoment(moments, moment);
    if (fsSnapshotId !== undefined) {
      result.fsSnapshotId = fsSnapshotId;
      const fsDiffBase = resolveFsDiffBaseForMoment(moments, moment);
      if (fsDiffBase !== undefined) result.fsDiffBase = fsDiffBase;
    }
  }
  return result;
}
