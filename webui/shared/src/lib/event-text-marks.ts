// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The marks the WebUI timeline shows on event text: tool output, command
 * output that `ah serve` turns into log events, and every other event whose
 * text the recorder's annotation stage annotates
 * (`specs/Clickable-Identifiers.md` § "Source-map format", § "Client
 * rendering and hit-testing").
 *
 * The stage sends the marks of an event's text as an event-text
 * `IdentifierSpans` batch (`source` {@link SPAN_ACTIVITY}). The batch counts
 * characters of the annotated text: the text it carries in `line_text`, or
 * else the text of the event whose timestamp is its `event_timestamp`. This
 * module places those marks; it recognizes nothing. Like the terminal
 * viewer's Agent Activity view (`crates/ah-tui/src/view_model/event_text_marks.rs`)
 * it keeps the marks of each line of annotated text keyed by the line's
 * text: a mark never spans a newline, and the marks of a line depend only on
 * its text, so any row that shows that line (a tool row's output, a log row)
 * can show them, and a row that shows the line changed (trimmed, numbered,
 * cleaned of an agent's wrapper) simply has no marks, never misplaced ones.
 *
 * Both tables are bounded, the oldest entry dropped first.
 */

import type { IdentifierSpansEvent, SessionEvent } from '@agent-harbor/rest-client';
import { SPAN_ACTIVITY, type LinkSpan } from './hit-test.js';
import { normalizeLinkTarget, type LinkTargetWire } from './linkify.js';

/** How many events' texts are kept for batches that name them. */
export const MAX_EVENT_TEXTS = 4096;
/** How many distinct marked lines are kept. */
export const MAX_MARKED_LINES = 4096;

/** The text of `event` the annotation stage annotates, or `null` (Rust `annotated_event_text`). */
export function annotatedEventText(event: SessionEvent): string | null {
  const record = event as unknown as Record<string, unknown>;
  const text = (key: string): string | null =>
    typeof record[key] === 'string' ? (record[key] as string) : null;
  switch (record['type']) {
    case 'thought':
      return text('thought');
    case 'log':
    case 'error':
      return text('message');
    case 'tool_result':
      return text('tool_output') ?? '';
    default:
      return null;
  }
}

/**
 * A lossless key for a timestamp value as the wire carries it (decimal text
 * or a number, in s, ms, µs or ns; or an ISO date), normalized to
 * nanoseconds so an event's timestamp and a batch's `event_timestamp` compare
 * whatever unit or encoding each one uses.
 */
export function timestampKey(value: unknown): string | null {
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) return null;
    return decimalToNanos(String(Math.trunc(value)));
  }
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (/^\d+$/.test(trimmed)) return decimalToNanos(trimmed);
    const millis = Date.parse(trimmed);
    return Number.isFinite(millis) ? (BigInt(millis) * 1_000_000n).toString() : null;
  }
  return null;
}

/** Unix seconds, ms, µs or ns as decimal digits → ns, by magnitude. */
function decimalToNanos(digits: string): string {
  const n = BigInt(digits);
  if (n < 100_000_000_000n) return (n * 1_000_000_000n).toString(); // seconds
  if (n < 100_000_000_000_000n) return (n * 1_000_000n).toString(); // milliseconds
  if (n < 100_000_000_000_000_000n) return (n * 1_000n).toString(); // microseconds
  return n.toString();
}

/** An event's own timestamp key (`timestamp`, else `ts`). */
function eventTimestampKey(event: SessionEvent): string | null {
  const record = event as unknown as Record<string, unknown>;
  return timestampKey(record['timestamp']) ?? timestampKey(record['ts']);
}

/** A map whose oldest key is dropped first. */
class BoundedMap<V> {
  private readonly map = new Map<string, V>();
  constructor(private readonly cap: number) {}
  get(key: string): V | undefined {
    return this.map.get(key);
  }
  has(key: string): boolean {
    return this.map.has(key);
  }
  set(key: string, value: V): void {
    if (!this.map.has(key) && this.map.size >= this.cap) {
      const oldest = this.map.keys().next();
      if (!oldest.done) this.map.delete(oldest.value);
    }
    this.map.set(key, value);
  }
  entries(): IterableIterator<[string, V]> {
    return this.map.entries();
  }
  delete(key: string): void {
    this.map.delete(key);
  }
}

/** One mark on a line, in code points of the line's text. */
interface LineMark {
  start: number;
  end: number;
  idKind: string;
  targets: LinkTargetWire[];
  keys: string[];
}

/** The lines of `text` with their start and end, in code points. */
function splitLines(text: string): { text: string; start: number; end: number }[] {
  const out: { text: string; start: number; end: number }[] = [];
  let start = 0;
  for (const line of text.split('\n')) {
    const length = [...line].length;
    out.push({ text: line, start, end: start + length });
    start += length + 1;
  }
  return out;
}

/** The UTF-16 index of code point `cp` in `text` (or `text.length`). */
function utf16Index(text: string, cp: number): number {
  let index = 0;
  let count = 0;
  for (const ch of text) {
    if (count === cp) return index;
    index += ch.length;
    count += 1;
  }
  return count === cp ? index : text.length;
}

/**
 * The event-text marks of one session, fed every event of the session's
 * stream in stream order ({@link EventTextMarks.observe}).
 */
export class EventTextMarks {
  /** Annotated text by event timestamp; `null` when two events with different texts share it. */
  private readonly texts = new BoundedMap<string | null>(MAX_EVENT_TEXTS);
  /** The marks of each marked line, by the line's text. */
  private readonly lines = new BoundedMap<LineMark[]>(MAX_MARKED_LINES);
  private generation = 0;

  /** Changes whenever the marks change: a cheap dependency for a renderer. */
  get version(): number {
    return this.generation;
  }

  /** Take one event of the stream. Returns whether the marks changed. */
  observe(event: SessionEvent): boolean {
    const record = event as unknown as Record<string, unknown>;
    if (record['type'] === 'identifier_spans') {
      return this.apply(event as unknown as IdentifierSpansEvent);
    }
    const text = annotatedEventText(event);
    if (text) {
      const key = eventTimestampKey(event);
      if (key !== null) {
        if (!this.texts.has(key)) this.texts.set(key, text);
        else if (this.texts.get(key) !== text) this.texts.set(key, null);
      }
    }
    return false;
  }

  /** Apply one `IdentifierSpans` batch: its event-text marks and its retractions. */
  apply(batch: IdentifierSpansEvent): boolean {
    let changed = this.retract(batch.retracted ?? []);
    if (batch.source !== SPAN_ACTIVITY || batch.spans.length === 0) {
      if (changed) this.generation += 1;
      return changed;
    }
    // The text the batch counts characters of: the one it carries, else its
    // event's. A batch whose event this view has not seen (or cannot tell
    // from another with the same timestamp) is not placed.
    let text: string | null | undefined = batch.line_text ? batch.line_text : undefined;
    if (text === undefined) {
      const key = timestampKey(batch.event_timestamp);
      text = key === null ? undefined : this.texts.get(key);
    }
    if (typeof text !== 'string') {
      if (changed) this.generation += 1;
      return changed;
    }
    const lines = splitLines(text);
    for (const span of batch.spans) {
      const line = lines.find(l => l.start <= span.start && span.end <= l.end);
      // A mark across a line break, or out of the text, is not placed.
      if (!line || span.start >= span.end) continue;
      const mark: LineMark = {
        start: span.start - line.start,
        end: span.end - line.start,
        idKind: span.id_kind,
        targets: span.targets,
        keys: span.targets.map(t => (t as { key?: string }).key ?? `file:${t.path}`),
      };
      const marks = this.lines.get(line.text) ?? [];
      const existing = marks.findIndex(m => m.start === mark.start && m.end === mark.end);
      if (existing >= 0) marks[existing] = mark;
      else marks.push(mark);
      marks.sort((a, b) => a.start - b.start || a.end - b.end);
      this.lines.set(line.text, marks);
      changed = true;
    }
    if (changed) this.generation += 1;
    return changed;
  }

  /** Drop the targets whose key is in `keys`, and the marks left with none. */
  private retract(keys: readonly string[]): boolean {
    if (keys.length === 0) return false;
    const gone = new Set(keys);
    let changed = false;
    for (const [line, marks] of [...this.lines.entries()]) {
      const kept = marks
        .map(mark => {
          const keep = mark.targets.filter((_, i) => !gone.has(mark.keys[i]!));
          if (keep.length === mark.targets.length) return mark;
          changed = true;
          return {
            ...mark,
            targets: keep,
            keys: mark.keys.filter(k => !gone.has(k)),
          };
        })
        .filter(mark => mark.targets.length > 0);
      if (kept.length === 0) this.lines.delete(line);
      else this.lines.set(line, kept);
    }
    return changed;
  }

  /**
   * The file marks on a displayed line of event text whose text is `line`,
   * as activity {@link LinkSpan}s in UTF-16 indexes of `line` (what
   * `LinkifiedText` expects). Empty when the line carries no marks.
   */
  fileLinksOnLine(line: string): LinkSpan[] {
    const marks = this.lines.get(line);
    if (!marks) return [];
    return marks
      .filter(mark => mark.idKind === 'file' && mark.targets.length > 0)
      .map(mark => ({
        kind: SPAN_ACTIVITY,
        start: utf16Index(line, mark.start),
        end: utf16Index(line, mark.end),
        line: null,
        targets: mark.targets.map(normalizeLinkTarget),
      }));
  }
}
