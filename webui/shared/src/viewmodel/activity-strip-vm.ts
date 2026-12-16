/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pure logic of the discreet activity strip (specs/WebUI-Task-Details-Page.md,
 * TDP-AREQ7): when a task was active and when it was idle, which event is nearest
 * the pointer, and what each event links to.
 *
 * Idle and active follow Session-Analytics.md § Session Activity Model: a session
 * is idle when it waits for the user (a question, or a turn that ended), and a
 * Manager continuation is never idle. The recorded stream has no explicit idle
 * events yet, so until the server sends `idleSpans` the spans are derived here
 * from what exists and marked approximate; the server's spans win when present.
 *
 * Every function is pure: time is an argument, nothing reads the clock.
 */

import { format, t } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/** Why a stretch of time was idle. */
export type IdleReason = 'feedback' | 'turn_end' | 'server';

export interface IdleSpan {
  startMs: number;
  endMs: number;
  reason: IdleReason;
  /** What the session waited for, for the popup ("waiting for your answer"). */
  label: string;
  /** True for a derived span; the server's spans are exact. */
  approximate: boolean;
}

/** An interval, open (`endMs` null) while it has not ended. */
export interface Interval {
  startMs: number;
  endMs: number | null;
}

/** A turn that ended, and when the next prompt came (null while none has). */
export interface TurnGap {
  endedAtMs: number;
  nextPromptAtMs: number | null;
}

export interface IdleInput {
  startMs: number;
  /** The end of the session; null while it runs (the strip then runs to `nowMs`). */
  endMs: number | null;
  nowMs: number;
  /** Open feedback requests, from the request to its answer. */
  feedbackIntervals?: Interval[];
  turns?: TurnGap[];
  /** Stretches a Manager continuation ran: never idle. */
  managerContinuations?: Interval[];
  /** The server's own idle spans, when it sends them. They win over everything derived. */
  serverIdleSpans?: IdleSpan[];
}

export type ActivityEventKind =
  | 'session_started'
  | 'session_ended'
  | 'compaction'
  | 'commit'
  | 'question'
  | 'sub_agent_started'
  | 'turn_end'
  | 'moment';

/** A thing that happened in the session, with what it is about when it is about something. */
export interface ActivityEvent {
  id: string;
  kind: ActivityEventKind;
  tMs: number;
  label: string;
  commitId?: string;
  /** A recorded moment's id (click-to-seek). */
  momentId?: string;
  /** The filesystem snapshot of a moment: only then can a branch start from it. */
  snapshotId?: string;
  compactionId?: string;
  sessionId?: string;
  questionId?: string;
}

export type ActivityLink =
  | { kind: 'diff'; label: string; commitId: string }
  | { kind: 'seek'; label: string; momentId: string }
  | { kind: 'summary'; label: string; compactionId: string }
  | { kind: 'session'; label: string; sessionId: string }
  | { kind: 'question'; label: string; questionId: string };

export type StripState = { state: 'active' } | { state: 'idle'; span: IdleSpan };

export interface StripSegment {
  kind: 'active' | 'idle';
  /** Where the segment starts and how wide it is, in percent of the bar. */
  startPct: number;
  widthPct: number;
  /** For an idle segment: whether it is derived. */
  approximate: boolean;
}

// =============================================================================
// Idle spans
// =============================================================================

/** The parts of `span` that no interval of `holes` covers. */
function subtract(span: IdleSpan, holes: Array<[number, number]>): IdleSpan[] {
  let pieces: IdleSpan[] = [span];
  for (const [holeStart, holeEnd] of holes) {
    pieces = pieces.flatMap(piece => {
      if (holeEnd <= piece.startMs || holeStart >= piece.endMs) return [piece];
      const out: IdleSpan[] = [];
      if (holeStart > piece.startMs) out.push({ ...piece, endMs: holeStart });
      if (holeEnd < piece.endMs) out.push({ ...piece, startMs: holeEnd });
      return out;
    });
  }
  return pieces;
}

/** Spans in start order, with overlapping and touching ones joined (the first one's label stays). */
function mergeOverlapping(sorted: readonly IdleSpan[]): IdleSpan[] {
  const merged: IdleSpan[] = [];
  for (const span of sorted) {
    const last = merged[merged.length - 1];
    if (last && span.startMs <= last.endMs) last.endMs = Math.max(last.endMs, span.endMs);
    else merged.push({ ...span });
  }
  return merged;
}

/**
 * The session's idle spans. The server's spans win when it sends any (an empty
 * answer is an answer: no idle time). Otherwise they are derived from the open
 * feedback requests and the gaps between a turn's end and the next prompt,
 * overlapping waits are one span, Manager continuations are cut out, and the
 * result is clamped to the session and marked approximate.
 */
export function deriveIdleSpans(input: IdleInput): IdleSpan[] {
  const end = input.endMs ?? input.nowMs;
  const clamp = (span: IdleSpan): IdleSpan => ({
    ...span,
    startMs: Math.max(span.startMs, input.startMs),
    endMs: Math.min(span.endMs, end),
  });
  const nonEmpty = (span: IdleSpan) => span.endMs > span.startMs;

  if (input.serverIdleSpans !== undefined) {
    // Overlapping spans from the server are one stretch too, so the bar never draws one over another.
    return mergeOverlapping(
      input.serverIdleSpans
        .map(span => clamp({ ...span, approximate: false }))
        .filter(nonEmpty)
        .sort((a, b) => a.startMs - b.startMs),
    );
  }

  const raw: IdleSpan[] = [
    ...(input.feedbackIntervals ?? []).map(
      (interval): IdleSpan => ({
        startMs: interval.startMs,
        endMs: interval.endMs ?? end,
        reason: 'feedback',
        label: format(t`waiting for your answer`),
        approximate: true,
      }),
    ),
    ...(input.turns ?? []).map(
      (turn): IdleSpan => ({
        startMs: turn.endedAtMs,
        endMs: turn.nextPromptAtMs ?? end,
        reason: 'turn_end',
        label: format(t`waiting for your next prompt`),
        approximate: true,
      }),
    ),
  ]
    .map(clamp)
    .filter(nonEmpty)
    .sort((a, b) => a.startMs - b.startMs);

  // Overlapping and touching waits are one stretch of waiting.
  const merged = mergeOverlapping(raw);

  const holes = (input.managerContinuations ?? []).map((interval): [number, number] => [
    interval.startMs,
    interval.endMs ?? end,
  ]);
  return merged.flatMap(span => subtract(span, holes)).filter(nonEmpty);
}

// =============================================================================
// Events
// =============================================================================

/**
 * The event nearest the pointer's time, ties to the earlier, or none when the
 * pointer is further than `reachMs` from every event (the strip converts its 24
 * px of reach to time).
 */
export function nearestEvent(
  events: readonly ActivityEvent[],
  tMs: number,
  reachMs: number,
): ActivityEvent | null {
  let best: ActivityEvent | null = null;
  let bestDistance = Infinity;
  for (const event of [...events].sort((a, b) => a.tMs - b.tMs)) {
    const distance = Math.abs(event.tMs - tMs);
    // Strictly nearer only: events are in time order, so a tie keeps the earlier one.
    if (distance < bestDistance) {
      best = event;
      bestDistance = distance;
    }
  }
  return best && bestDistance <= reachMs ? best : null;
}

/** What an event links to: the thing it is about, when it has what it needs to open it. */
export function eventLinks(event: ActivityEvent): ActivityLink[] {
  switch (event.kind) {
    case 'commit':
      return event.commitId
        ? [{ kind: 'diff', label: format(t`View diff`), commitId: event.commitId }]
        : [];
    case 'moment':
      return event.momentId
        ? [
            {
              kind: 'seek',
              label: format(t`See the agent’s screen then`),
              momentId: event.momentId,
            },
          ]
        : [];
    case 'compaction':
      return event.compactionId
        ? [
            {
              kind: 'summary',
              label: format(t`Read the summary`),
              compactionId: event.compactionId,
            },
          ]
        : [];
    case 'session_started':
    case 'sub_agent_started':
      return event.sessionId
        ? [{ kind: 'session', label: format(t`Open the session`), sessionId: event.sessionId }]
        : [];
    case 'question':
      return event.questionId
        ? [{ kind: 'question', label: format(t`Open the question`), questionId: event.questionId }]
        : [];
    case 'turn_end':
    case 'session_ended':
      return [];
  }
}

/** Fork here starts a new session from a moment's files and conversation: only a moment with a snapshot has them. */
export function canCreateBranch(event: ActivityEvent): boolean {
  return event.kind === 'moment' && Boolean(event.snapshotId);
}

// =============================================================================
// State and the bar
// =============================================================================

/** Whether the task was idle or active at `tMs`. */
export function stateAt(spans: readonly IdleSpan[], tMs: number): StripState {
  const span = spans.find(candidate => candidate.startMs <= tMs && tMs < candidate.endMs);
  return span ? { state: 'idle', span } : { state: 'active' };
}

function formatDuration(ms: number): string {
  const minutes = Math.floor(ms / 60_000);
  if (minutes < 1) return format(t`under a minute`);
  if (minutes < 60) {
    return format(t({ comment: 'minutes: a number of minutes (12 min)' })`${minutes} min`);
  }
  // A string, so 1,000 hours or more keep their English digits ungrouped.
  const hours = String(Math.floor(minutes / 60));
  const rest = minutes % 60;
  return rest === 0
    ? format(t({ comment: 'hours: a number of hours (3 h)' })`${hours} h`)
    : format(
        t({
          comment: 'hours, rest: a span in hours and minutes (1 h 5 min)',
        })`${hours} h ${rest} min`,
      );
}

/** The popup's line about the state: "Idle for 12 min: waiting for your answer (approximate)". */
export function describeState(state: StripState): string {
  if (state.state === 'active') return format(t({ ctx: 'session state' })`Active`);
  const { span } = state;
  // How long the whole wait lasted, wherever in it the pointer is: "Idle for 12 min: waiting for your answer".
  const duration = formatDuration(span.endMs - span.startMs);
  const reason = span.label;
  return span.approximate
    ? format(
        t({
          comment:
            'duration: how long the session waited (12 min); reason: what it waited for (waiting for your answer); the span is estimated',
        })`Idle for ${duration}: ${reason} (approximate)`,
      )
    : format(
        t({
          comment:
            'duration: how long the session waited (12 min); reason: what it waited for (waiting for your answer)',
        })`Idle for ${duration}: ${reason}`,
      );
}

/**
 * The bar as segments, active and idle in proportion over the session's span. A
 * session with no span has no bar.
 */
export function stripSegments(input: {
  startMs: number;
  endMs: number;
  spans: readonly IdleSpan[];
}): StripSegment[] {
  const total = input.endMs - input.startMs;
  if (total <= 0) return [];
  const pct = (ms: number) => ((ms - input.startMs) / total) * 100;
  const segments: StripSegment[] = [];
  let cursor = input.startMs;
  for (const span of [...input.spans].sort((a, b) => a.startMs - b.startMs)) {
    if (span.startMs > cursor) {
      segments.push({
        kind: 'active',
        startPct: pct(cursor),
        widthPct: pct(span.startMs) - pct(cursor),
        approximate: false,
      });
    }
    segments.push({
      kind: 'idle',
      startPct: pct(span.startMs),
      widthPct: pct(span.endMs) - pct(span.startMs),
      approximate: span.approximate,
    });
    cursor = span.endMs;
  }
  if (cursor < input.endMs) {
    segments.push({
      kind: 'active',
      startPct: pct(cursor),
      widthPct: pct(input.endMs) - pct(cursor),
      approximate: false,
    });
  }
  return segments;
}
