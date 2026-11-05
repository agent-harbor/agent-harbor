// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A model of xterm.js's terminal buffer for tests of the terminal links
 * (specs/WebUI-Terminal-Links.md TLINK-AREQ7).
 *
 * jsdom cannot run xterm.js's renderer, so tests that read the buffer use this
 * model of its `IBuffer` / `IBufferLine` / `IBufferCell` interfaces
 * (https://xtermjs.org/docs/api/terminal/interfaces/ibufferline/). It lays text
 * out into cells as xterm.js does: one cell per character, a wide character in
 * a width-2 cell followed by a width-0 cell, a wide character that does not fit
 * leaving a blank cell, and every row after the first of an auto-wrapped line
 * marked `isWrapped`. The real terminal is exercised by the Playwright test.
 */

import type { BufferLike, BufferLineLike } from '../terminal-buffer-text';

interface ModelCell {
  chars: string;
  width: number;
}

// The East Asian Wide ranges these tests use (Hangul Jamo, CJK, Hangul
// syllables, CJK compatibility) plus the emoji block.
const WIDE_RE = /[ᄀ-ᅟ⺀-꓏가-힣豈-﫿\u{1f300}-\u{1faff}]/u;

function layOut(text: string, cols: number): ModelCell[][] {
  const rows: ModelCell[][] = [[]];
  for (const char of Array.from(text)) {
    const width = WIDE_RE.test(char) ? 2 : 1;
    let row = rows[rows.length - 1]!;
    if (row.length + width > cols) {
      while (row.length < cols) row.push({ chars: '', width: 1 });
      row = [];
      rows.push(row);
    }
    row.push({ chars: char, width });
    if (width === 2) row.push({ chars: '', width: 0 });
  }
  return rows;
}

/** A buffer holding `lines`, each laid out on rows of its own `cols`. */
export function modelBuffer(lines: Array<{ text: string; cols: number }>): BufferLike {
  const rows: Array<{ cells: ModelCell[]; isWrapped: boolean }> = [];
  for (const { text, cols } of lines) {
    layOut(text, cols).forEach((cells, index) => {
      while (cells.length < cols) cells.push({ chars: '', width: 1 });
      rows.push({ cells, isWrapped: index > 0 });
    });
  }
  return {
    get length() {
      return rows.length;
    },
    getLine(y: number): BufferLineLike | undefined {
      const row = rows[y];
      if (!row) return undefined;
      return {
        isWrapped: row.isWrapped,
        length: row.cells.length,
        getCell: (x: number) => {
          const cell = row.cells[x];
          return cell ? { getChars: () => cell.chars, getWidth: () => cell.width } : undefined;
        },
      };
    },
  };
}
