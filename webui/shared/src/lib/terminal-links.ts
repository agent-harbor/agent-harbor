// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * xterm.js terminal-buffer click-to-open overlay (Session-Viewer-UI-Extensions
 * FM4 — the M8 deferral).
 *
 * The recorder's annotation stage reads the vt100 grid of the agent's terminal
 * and writes `source=terminal` link spans that `ah serve` relays over the
 * existing `/events` stream, each stamped with the PTY byte offset of its line's
 * first byte (`anchor_byte`, when the stream wrote that line) plus the absolute
 * vt100 line index and column range (see
 * `crates/ah-recorder/src/annotation_stage.rs`; `ah serve` only relays them in
 * `crates/ah-rest-server/src/executor.rs`'s `handle_recorder_connection`).
 *
 * This module positions those server-provided spans onto the xterm grid. It
 * performs NO path detection of its own — it only maps spans the executor
 * already resolved (the no-client-side-detection rule of
 * `specs/Clickable-Identifiers.md`). Two pieces:
 *
 * 1. {@link TerminalAnchorTracker} — mirrors the same PTY byte stream xterm
 *    renders and records, for each line start, which xterm absolute buffer line
 *    it landed on, so a span's `anchor_byte` maps to a live grid line even when
 *    xterm wraps or scrolls (which the server's simple line index does not
 *    track).
 * 2. {@link terminalGridLinksForBufferLine} — given the spans and a buffer line,
 *    returns the clickable column ranges to register with xterm's link provider.
 */

import { SPAN_TERMINAL, type LinkSpan, type LinkTarget } from './hit-test.js';
import { readLogicalLine, type BufferLike, type CellRange } from './terminal-buffer-text.js';

/** A clickable terminal link resolved onto one xterm buffer line. */
export interface TerminalGridLink {
  /** 1-based inclusive start column (xterm's `IBufferRange` convention). */
  startCol: number;
  /** 1-based inclusive end column. */
  endCol: number;
  /** The span's resolved targets (already ranked by the executor). */
  targets: LinkTarget[];
  /** Display label — the top-ranked target's path. */
  text: string;
}

/**
 * Records the correspondence between PTY byte offsets (the `anchor_byte` the
 * executor stamps on each terminal link span) and xterm absolute buffer lines.
 *
 * It is fed the exact same PTY byte stream xterm renders. At every `\n` it asks
 * the terminal where the cursor now sits (its 0-based absolute buffer line) and
 * records that as the buffer line of the *next* line's first byte — the byte the
 * server will report as a subsequent span's `anchor_byte`. Because it observes
 * the real terminal (via {@link WriteSegment}'s post-write callback), it stays
 * correct across auto-wrap and scrollback, unlike the server's naive
 * newline-count line index.
 */
export type CurrentBufferLine = () => number;

/**
 * Writes one PTY segment to the terminal, invoking `done` once the terminal has
 * parsed it (so the cursor position reflects the write). In production this is
 * `term.write(seg, done)`.
 */
export type WriteSegment = (segment: Uint8Array, done: () => void) => void;

const NEWLINE = 0x0a;

export class TerminalAnchorTracker {
  private writtenBytes = 0;
  private readonly byteToLine = new Map<number, number>();

  constructor(private readonly currentBufferLine: CurrentBufferLine) {
    // The first terminal line begins at PTY byte 0 on the cursor's current
    // buffer line (0 for a fresh terminal).
    this.byteToLine.set(0, this.currentBufferLine());
  }

  /**
   * Feed a PTY chunk, writing it to the terminal split at line boundaries so the
   * post-`\n` cursor line can be sampled for each new line start.
   */
  feed(bytes: Uint8Array, write: WriteSegment): void {
    let segStart = 0;
    for (let i = 0; i < bytes.length; i += 1) {
      if (bytes[i] !== NEWLINE) continue;
      const segment = bytes.subarray(segStart, i + 1);
      const nextLineByte = this.writtenBytes + segment.length;
      write(segment, () => {
        // After the '\n' the cursor sits at the start of the next buffer line.
        this.byteToLine.set(nextLineByte, this.currentBufferLine());
      });
      this.writtenBytes += segment.length;
      segStart = i + 1;
    }
    if (segStart < bytes.length) {
      const segment = bytes.subarray(segStart);
      write(segment, () => {});
      this.writtenBytes += segment.length;
    }
  }

  /** The 0-based absolute buffer line a span's `anchor_byte` maps to, if known. */
  lineFor(anchorByte: number): number | undefined {
    return this.byteToLine.get(anchorByte);
  }

  /**
   * Paint the terminal from a screen snapshot that stands at PTY offset
   * `offset` (`undefined` when unknown), writing `snapshot` with `write`.
   *
   * A snapshot is not PTY output: what the tracker knew of earlier lines no
   * longer describes the buffer, and the next byte fed is PTY byte `offset`,
   * on the line the cursor is on once the snapshot is drawn. The byte count
   * moves at once, so output fed right after is counted from `offset`; the
   * line is sampled when the terminal has parsed the snapshot. Spans anchored
   * before the snapshot have no line any more, and with an unknown offset
   * nothing is anchored until the next snapshot.
   */
  paintSnapshot(snapshot: Uint8Array, offset: number | undefined, write: WriteSegment): void {
    this.byteToLine.clear();
    this.writtenBytes = offset ?? Number.NaN;
    write(snapshot, () => {
      if (offset !== undefined) this.byteToLine.set(offset, this.currentBufferLine());
    });
  }

  /** Total PTY bytes fed so far (the running global byte offset). */
  get bytesWritten(): number {
    return this.writtenBytes;
  }
}

/**
 * Return the clickable grid links on `absoluteLine` (0-based xterm buffer line).
 *
 * Each terminal span is positioned by its `anchor_byte` via `lineForAnchor`
 * (the {@link TerminalAnchorTracker}); when the tracker has no entry for the
 * anchor (e.g. a line not yet written) the span's own absolute `line` index is
 * used as a fallback. Zero-target spans never produce a link. No path detection
 * happens here — the spans are already resolved by the executor.
 */
export function terminalGridLinksForBufferLine(
  spans: LinkSpan[],
  absoluteLine: number,
  lineForAnchor: (anchorByte: number) => number | undefined,
): TerminalGridLink[] {
  const links: TerminalGridLink[] = [];
  for (const span of spans) {
    if (span.kind !== SPAN_TERMINAL) continue;
    if (span.targets.length === 0) continue;
    if (span.end <= span.start) continue;
    const mapped = span.anchorByte !== undefined ? lineForAnchor(span.anchorByte) : undefined;
    const line = mapped ?? span.line ?? -1;
    if (line !== absoluteLine) continue;
    links.push({
      // Span columns are 0-based `[start, end)`; xterm ranges are 1-based and
      // inclusive, so start+1 .. end.
      startCol: span.start + 1,
      endCol: span.end,
      targets: span.targets,
      text: span.targets[0]!.path,
    });
  }
  return links;
}

/**
 * A mark the recorder's annotation stage made on one logical line of the
 * agent's terminal, placed by the line's text (an `IdentifierSpans` batch of
 * the terminal source, `specs/Clickable-Identifiers.md` § "Source-map
 * format"): `start` and `end` count Unicode scalar values of `lineText`.
 */
export interface TerminalTextSpan {
  /** The logical line's text, trailing blanks removed. */
  lineText: string;
  start: number;
  end: number;
  targets: LinkTarget[];
}

/** A mark placed on the viewer's own grid by the text of its line. */
export interface TerminalTextLink {
  range: CellRange;
  targets: LinkTarget[];
  /** Display label, the top-ranked target's path. */
  text: string;
}

/**
 * The marks on the logical line that starts on buffer row `y` (0-based), found
 * by comparing the line's text on the grid with the text each span was made
 * for. A terminal that scrolls by region or redraws in place puts a line at a
 * different absolute row than the recorder's grid did, and at a different PTY
 * byte, so neither `line` nor `anchor_byte` can place it; the text can.
 * Nothing is recognized here: a line that no span names has no links, and a
 * row inside a wrapped line (not its first row) yields none, so each line is
 * answered once.
 */
export function terminalTextLinksOnRow(
  spans: TerminalTextSpan[],
  buffer: BufferLike,
  y: number,
): TerminalTextLink[] {
  if (spans.length === 0) return [];
  const line = readLogicalLine(buffer, y);
  if (line.startY !== y) return [];
  const text = line.text.replace(/\s+$/u, '');
  if (text === '') return [];
  // Span offsets count scalar values; the line's text is indexed by UTF-16 units.
  const scalars = Array.from(text);
  const unitOffset = (scalar: number): number =>
    scalars.slice(0, scalar).reduce((units, char) => units + char.length, 0);
  const links: TerminalTextLink[] = [];
  for (const span of spans) {
    if (span.lineText !== text || span.targets.length === 0 || span.end <= span.start) continue;
    const range = line.rangeFor(unitOffset(span.start), unitOffset(span.end));
    if (!range) continue;
    links.push({ range, targets: span.targets, text: span.targets[0]!.path });
  }
  return links;
}
