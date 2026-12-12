/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A terminal session over time (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ16): output chunks and resizes at their times, from a recording's
 * PTY frames or from an asciicast v2 file, played back by `CastPlayer`.
 */

import type { RecordedPtyFrame } from '../fixtures/recorded/types';

/** One step of a session: output written, or the terminal resized, at `t` seconds. */
export type CastEvent =
  | { t: number; data: string; resize?: undefined }
  | { t: number; data?: undefined; resize: { cols: number; rows: number } };

export interface CastMark {
  t: number;
  label: string;
}

export interface TermCast {
  cols: number;
  rows: number;
  events: CastEvent[];
  /** Moments worth a mark on the scrubber (key-script steps, session events). */
  marks: CastMark[];
}

const decoder = new TextDecoder();

function base64Text(data: string): string {
  const bytes = Uint8Array.from(atob(data), char => char.charCodeAt(0));
  return decoder.decode(bytes);
}

/**
 * The recording's PTY frames as a cast: times relative to the first frame, the
 * first resize (or `fallback`) as the starting size.
 */
export function castFromPtyFrames(
  frames: readonly RecordedPtyFrame[],
  fallback: { cols: number; rows: number } = { cols: 120, rows: 36 },
): TermCast {
  const start = frames[0]?.timestamp ?? 0;
  // Timestamps are milliseconds when they look like epoch milliseconds.
  const scale = start > 1e11 ? 1000 : 1;
  const firstResize = frames.find(frame => frame.type === 'terminal_resize');
  const size =
    firstResize?.type === 'terminal_resize'
      ? { cols: firstResize.cols, rows: firstResize.rows }
      : fallback;
  const events: CastEvent[] = frames.map(frame => {
    const t = (frame.timestamp - start) / scale;
    return frame.type === 'terminal'
      ? { t, data: base64Text(frame.data) }
      : { t, resize: { cols: frame.cols, rows: frame.rows } };
  });
  return { ...size, events, marks: [] };
}

/** An asciicast v2 file (header line, then `[t, "o"|"r"|"m", data]` lines). */
export function parseAsciicast(text: string): TermCast {
  const lines = text.split('\n').filter(line => line.trim() !== '');
  const header = JSON.parse(lines[0] ?? '{}') as { width?: number; height?: number };
  const events: CastEvent[] = [];
  const marks: CastMark[] = [];
  for (const line of lines.slice(1)) {
    const [t, code, data] = JSON.parse(line) as [number, string, string];
    if (code === 'o') events.push({ t, data });
    else if (code === 'r') {
      const [cols, rows] = data.split('x').map(Number);
      if (cols && rows) events.push({ t, resize: { cols, rows } });
    } else if (code === 'm') marks.push({ t, label: data });
  }
  return { cols: header.width ?? 80, rows: header.height ?? 24, events, marks };
}

/** The cast with every pause longer than `limit` seconds cut to `limit` (asciinema's idle limit). */
export function compressIdle(cast: TermCast, limit = 2): TermCast {
  let shift = 0;
  let last = 0;
  const at = (t: number) => {
    const gap = t - last;
    if (gap > limit) shift += gap - limit;
    last = t;
    return t - shift;
  };
  // Events and marks share one clock: merge them in time order.
  const timeline = [
    ...cast.events.map((event, index) => ({ t: event.t, kind: 'event' as const, index })),
    ...cast.marks.map((mark, index) => ({ t: mark.t, kind: 'mark' as const, index })),
  ].sort((a, b) => a.t - b.t);
  const events = [...cast.events];
  const marks = [...cast.marks];
  for (const item of timeline) {
    const t = at(item.t);
    if (item.kind === 'event') events[item.index] = { ...cast.events[item.index]!, t };
    else marks[item.index] = { ...cast.marks[item.index]!, t };
  }
  return { ...cast, events, marks };
}

/** The cast's length in seconds. */
export function castDuration(cast: TermCast): number {
  return Math.max(cast.events.at(-1)?.t ?? 0, cast.marks.at(-1)?.t ?? 0);
}

/** How many events happened at or before `t`. */
export function eventsUpTo(cast: TermCast, t: number): number {
  let lo = 0;
  let hi = cast.events.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (cast.events[mid]!.t <= t) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}
