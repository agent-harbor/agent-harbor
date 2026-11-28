// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Reading one *logical* line out of an xterm.js buffer
 * (specs/WebUI-Terminal-Links.md, TLINK-AREQ7).
 *
 * xterm.js stores the screen as rows of cells. A line longer than the grid
 * auto-wraps onto the next row, which it marks `isWrapped`
 * (https://xtermjs.org/docs/api/terminal/interfaces/ibufferline/). A link
 * provider is asked about one row, but a path can start on the row above, so
 * the reader joins the rows of the logical line and keeps, for every UTF-16
 * offset of the joined text, the cell it came from. Columns are counted in
 * cells: a wide character occupies a width-2 cell followed by a width-0 one,
 * which contributes no text.
 *
 * The interfaces below are the subset of xterm.js's `IBuffer`, `IBufferLine`
 * and `IBufferCell` the reader uses, so the real buffer satisfies them and a
 * test can supply a model.
 */

export interface BufferCellLike {
  getChars(): string;
  getWidth(): number;
}

export interface BufferLineLike {
  readonly isWrapped: boolean;
  readonly length: number;
  getCell(x: number): BufferCellLike | undefined;
}

export interface BufferLike {
  readonly length: number;
  getLine(y: number): BufferLineLike | undefined;
}

/** A 1-based, inclusive cell range, xterm.js's `IBufferRange`. */
export interface CellRange {
  start: { x: number; y: number };
  end: { x: number; y: number };
}

export interface LogicalLine {
  /** The joined text of the line's rows (empty cells read as spaces). */
  text: string;
  /** 0-based buffer row the line starts on. */
  startY: number;
  /** 0-based buffer row the line ends on. */
  endY: number;
  /** The cell range of `text.slice(start, end)`, or undefined when empty or out of range. */
  rangeFor(start: number, end: number): CellRange | undefined;
}

/**
 * A logical line spans at most this many rows. Without a bound, a buffer of
 * one endlessly wrapped line would be read whole on every hover.
 */
const MAX_LOGICAL_ROWS = 64;

interface CellOrigin {
  x: number;
  y: number;
  width: number;
}

/** The logical line that buffer row `y` (0-based) belongs to. */
export function readLogicalLine(buffer: BufferLike, y: number): LogicalLine {
  const empty: LogicalLine = { text: '', startY: y, endY: y, rangeFor: () => undefined };
  if (!buffer.getLine(y)) return empty;

  let startY = y;
  while (startY > 0 && y - startY < MAX_LOGICAL_ROWS && buffer.getLine(startY)?.isWrapped) {
    startY -= 1;
  }

  let text = '';
  const origins: CellOrigin[] = [];
  let row = startY;
  for (; row < startY + MAX_LOGICAL_ROWS; row += 1) {
    const line = buffer.getLine(row);
    if (!line || (row > startY && !line.isWrapped)) break;
    for (let x = 0; x < line.length; x += 1) {
      const cell = line.getCell(x);
      if (!cell) continue;
      const width = cell.getWidth();
      // The trailing half of a wide character carries no text.
      if (width === 0) continue;
      const chars = cell.getChars() || ' ';
      text += chars;
      for (let unit = 0; unit < chars.length; unit += 1) origins.push({ x, y: row, width });
    }
  }
  const endY = Math.max(startY, row - 1);

  return {
    text,
    startY,
    endY,
    rangeFor(start: number, end: number): CellRange | undefined {
      if (start < 0 || end <= start || end > origins.length) return undefined;
      const first = origins[start]!;
      const last = origins[end - 1]!;
      return {
        start: { x: first.x + 1, y: first.y + 1 },
        // The last cell of a wide character is `x + width - 1`; 1-based adds one.
        end: { x: last.x + last.width, y: last.y + 1 },
      };
    },
  };
}
