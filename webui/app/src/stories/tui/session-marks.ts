/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The scrubber marks of a recorded session (WTA-AREQ16): one per prompt,
 * tool run, file edit, sub-agent and finished turn, at its time relative to
 * the recording's first terminal frame.
 */

import type { CastMark } from './cast';

type FeedEvent = Record<string, unknown> & { type?: string };

/** An event's time in epoch milliseconds (`ts` ISO, or `timestamp` epoch ms), if it has one. */
function eventMillis(event: FeedEvent): number | undefined {
  const stamp = event['timestamp'];
  if (typeof stamp === 'string' || typeof stamp === 'number') {
    const ms = Number(stamp);
    if (ms > 1e11) return ms;
  }
  const ts = event['ts'];
  if (typeof ts === 'string') {
    const ms = Date.parse(ts);
    // The recorder stamps preamble events at the epoch; they have no time.
    if (Number.isFinite(ms) && ms > 1e11) return ms;
  }
  return undefined;
}

function short(text: unknown, max = 48): string {
  const line = String(text ?? '')
    .replace(/\s+/g, ' ')
    .trim();
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

function label(event: FeedEvent): string | undefined {
  switch (event.type) {
    case 'user_input':
      return `prompt: ${short(event['content'])}`;
    case 'tool_execution':
      return `tool: ${short(event['tool_name'])} ${short(event['tool_args'], 32)}`.trim();
    case 'file_edit':
      return `edit: ${short(event['file_path'])}`;
    case 'sub_agent':
      return 'sub-agent';
    case 'turn_complete':
      return 'turn complete';
    default:
      return undefined;
  }
}

/** Marks for `events`, in seconds after `startMillis` (the first terminal frame). */
export function sessionMarks(events: readonly unknown[], startMillis: number): CastMark[] {
  const marks: CastMark[] = [];
  for (const raw of events) {
    const event = raw as FeedEvent;
    const text = label(event);
    const ms = eventMillis(event);
    if (text === undefined || ms === undefined || ms < startMillis) continue;
    marks.push({ t: (ms - startMillis) / 1000, label: text });
  }
  return marks.sort((a, b) => a.t - b.t);
}
