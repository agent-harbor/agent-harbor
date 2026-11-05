// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Logical-line reader tests (specs/WebUI-Terminal-Links.md TLINK-AREQ7).
 *
 * The reader works on xterm.js's buffer interface (`IBuffer`, `IBufferLine`,
 * `IBufferCell`: https://xtermjs.org/docs/api/terminal/interfaces/ibufferline/).
 * The buffer is the model of `__fixtures__/model-terminal-buffer.ts`; the real
 * terminal is exercised by the Playwright test's wrapped path.
 */

import { describe, expect, it } from 'vitest';

import { modelBuffer as bufferOf } from './__fixtures__/model-terminal-buffer';
import { readLogicalLine } from './terminal-buffer-text';

describe('TLINK-AREQ7: logical lines', () => {
  it('tlink_areq7_wrapped_token_and_wide_cells', () => {
    // Row 0 is a short line; rows 1-2 are one 30-column line that wraps.
    const path = 'crates/ah-recorder/src/link_resolver.rs';
    const buffer = bufferOf([
      { text: 'hello', cols: 30 },
      { text: `⏺ Read(${path})`, cols: 30 },
    ]);
    // Whichever row the pointer is on, the whole logical line comes back.
    for (const y of [1, 2]) {
      const line = readLogicalLine(buffer, y);
      expect(line.text.trimEnd()).toBe(`⏺ Read(${path})`);
      expect(line.startY).toBe(1);
      const start = line.text.indexOf(path);
      // xterm ranges: 1-based, inclusive, (x, y) in cells.
      expect(line.rangeFor(start, start + path.length)).toEqual({
        start: { x: 8, y: 2 },
        end: { x: 16, y: 3 },
      });
    }
    expect(readLogicalLine(buffer, 0).text.trimEnd()).toBe('hello');
  });

  it('tlink_areq7_wide_characters_do_not_shift_columns', () => {
    // Two wide characters take four cells before the path.
    const buffer = bufferOf([{ text: '日本 src/lib.rs', cols: 40 }]);
    const line = readLogicalLine(buffer, 0);
    const start = line.text.indexOf('src/lib.rs');
    expect(line.rangeFor(start, start + 'src/lib.rs'.length)).toEqual({
      start: { x: 6, y: 1 },
      end: { x: 15, y: 1 },
    });
  });

  it('tlink_areq7_a_wide_character_at_the_end_of_a_range_covers_both_cells', () => {
    const buffer = bufferOf([{ text: 'ab日', cols: 10 }]);
    const line = readLogicalLine(buffer, 0);
    expect(line.rangeFor(0, 3)).toEqual({ start: { x: 1, y: 1 }, end: { x: 4, y: 1 } });
  });

  it('tlink_areq7_rows_outside_the_buffer_read_empty', () => {
    const buffer = bufferOf([{ text: 'x', cols: 10 }]);
    expect(readLogicalLine(buffer, 5).text).toBe('');
  });
});
