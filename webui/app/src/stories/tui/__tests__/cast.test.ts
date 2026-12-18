/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ16: a session's terminal over time — from a recording's PTY frames
 * or an asciicast v2 file — with long pauses cut, and its marks on the same
 * clock.
 */

import { describe, expect, it } from 'vitest';

import { castDuration, castFromPtyFrames, compressIdle, eventsUpTo, parseAsciicast } from '../cast';
import { sessionMarks } from '../session-marks';

const b64 = (text: string) => btoa(String.fromCharCode(...new TextEncoder().encode(text)));

describe('cast (WTA-AREQ16)', () => {
  it('reads PTY frames: epoch-ms times from the first frame, the first resize as the size', () => {
    const cast = castFromPtyFrames([
      { type: 'terminal_resize', cols: 100, rows: 30, timestamp: 1_796_000_000_000 },
      { type: 'terminal', encoding: 'base64', data: b64('héllo ✻'), timestamp: 1_796_000_001_500 },
    ]);
    expect([cast.cols, cast.rows]).toEqual([100, 30]);
    expect(cast.events).toEqual([
      { t: 0, resize: { cols: 100, rows: 30 } },
      { t: 1.5, data: 'héllo ✻' },
    ]);
  });

  it('reads asciicast v2: output, resizes and markers', () => {
    const cast = parseAsciicast(
      [
        '{"version": 2, "width": 120, "height": 36}',
        '[0.5, "o", "a"]',
        '[1.0, "r", "80x24"]',
        '[1.2, "m", "open-one"]',
        '[2.0, "o", "b"]',
        '',
      ].join('\n'),
    );
    expect([cast.cols, cast.rows]).toEqual([120, 36]);
    expect(cast.events).toEqual([
      { t: 0.5, data: 'a' },
      { t: 1, resize: { cols: 80, rows: 24 } },
      { t: 2, data: 'b' },
    ]);
    expect(cast.marks).toEqual([{ t: 1.2, label: 'open-one' }]);
  });

  it('cuts pauses longer than the limit, moving marks with the events', () => {
    const cast = compressIdle(
      {
        cols: 80,
        rows: 24,
        events: [
          { t: 1, data: 'a' },
          { t: 11, data: 'b' },
          { t: 12, data: 'c' },
        ],
        marks: [{ t: 11.5, label: 'tool' }],
      },
      2,
    );
    expect(cast.events.map(event => event.t)).toEqual([1, 3, 4]);
    expect(cast.marks).toEqual([{ t: 3.5, label: 'tool' }]);
    expect(castDuration(cast)).toBe(4);
  });

  it('counts the events at or before a time', () => {
    const cast = parseAsciicast(
      '{"width":80,"height":24}\n[1,"o","a"]\n[2,"o","b"]\n[2,"o","c"]\n',
    );
    expect([0.5, 1, 1.9, 2, 9].map(t => eventsUpTo(cast, t))).toEqual([0, 1, 1, 3, 3]);
  });

  it('marks prompts, tools, edits and sub-agents at their time; preamble and other events none', () => {
    const start = Date.parse('2026-12-05T07:13:00.000Z');
    const marks = sessionMarks(
      [
        { type: 'status', ts: '1970-01-01T00:00:00.000Z' },
        { type: 'user_input', content: 'Create a\nutils module', ts: '2026-12-05T07:13:09.000Z' },
        { type: 'thinking', ts: '2026-12-05T07:13:10.000Z' },
        {
          type: 'tool_execution',
          tool_name: 'Bash',
          tool_args: 'cargo clippy',
          ts: '2026-12-05T07:13:17.500Z',
        },
        { type: 'sub_agent', timestamp: String(start + 20_000) },
        { type: 'file_edit', file_path: 'src/utils.rs', ts: '2026-12-05T07:12:00.000Z' },
      ],
      start,
    );
    expect(marks).toEqual([
      { t: 9, label: 'prompt: Create a utils module' },
      { t: 17.5, label: 'tool: Bash cargo clippy' },
      { t: 20, label: 'sub-agent' },
    ]);
  });
});
