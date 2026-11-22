// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, expect, it } from 'vitest';

import { SPAN_ACTIVITY, SPAN_TERMINAL, type LinkSpan } from './hit-test';
import { modelBuffer } from './__fixtures__/model-terminal-buffer';
import {
  TerminalAnchorTracker,
  terminalGridLinksForBufferLine,
  terminalTextLinksOnRow,
  type TerminalTextSpan,
} from './terminal-links';

const enc = new TextEncoder();

/** A terminal span in the shape `normalizeLinkSpans` produces from the wire. */
function terminalSpan(overrides: Partial<LinkSpan>): LinkSpan {
  return {
    kind: SPAN_TERMINAL,
    start: 0,
    end: 1,
    line: 0,
    anchorByte: 0,
    targets: [{ path: 'src/foo.rs' }],
    ...overrides,
  };
}

describe('TerminalAnchorTracker', () => {
  it('maps anchor_byte to the xterm buffer line the byte stream actually landed on', () => {
    // A fake terminal whose cursor line advances as segments are written. The
    // FIRST logical line WRAPS across two buffer rows; the naive newline-count
    // line index the server stamps (`line`) would put the second line at row 1,
    // but its bytes actually begin on buffer row 2. The tracker observes the
    // real terminal, so `anchor_byte` maps to the true row.
    let bufferLine = 0;
    const tracker = new TerminalAnchorTracker(() => bufferLine);

    const line1 = enc.encode('a-very-long-first-line-that-wraps\n');
    const line2 = enc.encode('see src/foo.rs\n');

    // Writing line1 occupies TWO buffer rows (wrap); line2 occupies one.
    tracker.feed(line1, (_seg, done) => {
      bufferLine += 2;
      done();
    });
    tracker.feed(line2, (_seg, done) => {
      bufferLine += 1;
      done();
    });

    expect(tracker.lineFor(0)).toBe(0); // first line starts at row 0
    expect(tracker.lineFor(line1.length)).toBe(2); // second line starts at row 2, not 1
    expect(tracker.bytesWritten).toBe(line1.length + line2.length);
  });

  it('positions a terminal span onto the grid by anchor_byte, overriding a stale line index', () => {
    let bufferLine = 0;
    const tracker = new TerminalAnchorTracker(() => bufferLine);
    const line1 = enc.encode('a-very-long-first-line-that-wraps\n');
    const line2 = enc.encode('see src/foo.rs\n');
    tracker.feed(line1, (_seg, done) => {
      bufferLine += 2;
      done();
    });
    tracker.feed(line2, (_seg, done) => {
      bufferLine += 1;
      done();
    });

    // Span for `src/foo.rs` in line2: anchor_byte is correct (start of line2),
    // but `line` is the STALE naive index (1) that ignores the wrap.
    const span = terminalSpan({
      start: 4,
      end: 14,
      line: 1,
      anchorByte: line1.length,
      targets: [{ path: 'src/foo.rs', modifiedInSession: true }],
    });

    const lineFor = (b: number) => tracker.lineFor(b);

    // Positioned on the REAL row (2) via anchor_byte — 1-based inclusive cols.
    const onRow2 = terminalGridLinksForBufferLine([span], 2, lineFor);
    expect(onRow2).toHaveLength(1);
    expect(onRow2[0]).toMatchObject({ startCol: 5, endCol: 14, text: 'src/foo.rs' });

    // NOT on the stale row the `line` index alone would suggest.
    expect(terminalGridLinksForBufferLine([span], 1, lineFor)).toHaveLength(0);
  });
});

describe('terminalGridLinksForBufferLine', () => {
  const lineForNone = () => undefined;

  it('falls back to the span line index when the anchor is not yet tracked', () => {
    const span = terminalSpan({ start: 4, end: 14, line: 3, anchorByte: 999 });
    expect(terminalGridLinksForBufferLine([span], 3, lineForNone)).toHaveLength(1);
    expect(terminalGridLinksForBufferLine([span], 2, lineForNone)).toHaveLength(0);
  });

  it('ignores activity spans, zero-target spans, and empty ranges', () => {
    const activity: LinkSpan = {
      kind: SPAN_ACTIVITY,
      start: 0,
      end: 5,
      line: null,
      targets: [{ path: 'x.rs' }],
    };
    const noTargets = terminalSpan({ start: 0, end: 5, line: 0, targets: [] });
    const empty = terminalSpan({ start: 3, end: 3, line: 0 });
    expect(terminalGridLinksForBufferLine([activity, noTargets, empty], 0, lineForNone)).toEqual(
      [],
    );
  });

  it('carries all ranked targets so the handler can open the top one', () => {
    const span = terminalSpan({
      start: 0,
      end: 6,
      line: 0,
      anchorByte: 0,
      targets: [{ path: 'a/foo.rs' }, { path: 'b/foo.rs' }],
    });
    const [link] = terminalGridLinksForBufferLine([span], 0, () => 0);
    expect(link?.targets.map(t => t.path)).toEqual(['a/foo.rs', 'b/foo.rs']);
    expect(link?.text).toBe('a/foo.rs');
  });

  it('counts PTY offsets from where a snapshot stands', () => {
    let line = 0;
    const tracker = new TerminalAnchorTracker(() => line);
    const write = (_segment: Uint8Array, done: () => void) => done();
    tracker.feed(new TextEncoder().encode('old line\n'), (segment, done) => {
      line += 1;
      write(segment, done);
    });
    expect(tracker.lineFor(9)).toBe(1);

    line = 40; // the cursor after the snapshot is drawn
    tracker.paintSnapshot(new TextEncoder().encode('\x1bcSNAPSHOT'), 5000, write);
    expect(tracker.lineFor(9), 'anchors before the snapshot are gone').toBeUndefined();
    expect(tracker.lineFor(5000)).toBe(40);
    expect(tracker.bytesWritten).toBe(5000);
    tracker.feed(new TextEncoder().encode('next\n'), (segment, done) => {
      line += 1;
      write(segment, done);
    });
    expect(tracker.lineFor(5005)).toBe(41);
  });
});

describe('terminalTextLinksOnRow (marks placed by the text of their line)', () => {
  const lineText = '• The parser is defined in src/foo.rs, not in src/missing.rs.';
  const span: TerminalTextSpan = {
    lineText,
    start: 27,
    end: 37,
    targets: [{ path: 'src/foo.rs' }],
  };

  it('places the mark on the row that shows the line, wherever that row is', () => {
    // The recorder's grid held this line far lower; only its text names it.
    for (const rows of [
      [
        { text: 'banner', cols: 100 },
        { text: lineText, cols: 100 },
      ],
      [
        { text: 'a', cols: 100 },
        { text: 'b', cols: 100 },
        { text: 'c', cols: 100 },
        { text: lineText, cols: 100 },
      ],
    ]) {
      const buffer = modelBuffer(rows);
      const y = rows.length - 1;
      const links = terminalTextLinksOnRow([span], buffer, y);
      expect(links).toHaveLength(1);
      expect(links[0]!.text).toBe('src/foo.rs');
      // 1-based inclusive cells: columns 28..37 of the row.
      expect(links[0]!.range).toEqual({ start: { x: 28, y: y + 1 }, end: { x: 37, y: y + 1 } });
    }
  });

  it('places a mark on a line that wraps, once, from its first row', () => {
    const buffer = modelBuffer([{ text: lineText, cols: 30 }]);
    expect(terminalTextLinksOnRow([span], buffer, 1)).toEqual([]);
    const links = terminalTextLinksOnRow([span], buffer, 0);
    expect(links).toHaveLength(1);
    expect(links[0]!.range.start.y).toBe(1);
    expect(links[0]!.range.end.y).toBe(2);
  });

  it('places nothing on a line whose text no span was made for (negative control)', () => {
    const buffer = modelBuffer([{ text: 'see src/foo.rs here', cols: 100 }]);
    expect(terminalTextLinksOnRow([span], buffer, 0)).toEqual([]);
    expect(terminalTextLinksOnRow([], modelBuffer([{ text: lineText, cols: 100 }]), 0)).toEqual([]);
  });
});
