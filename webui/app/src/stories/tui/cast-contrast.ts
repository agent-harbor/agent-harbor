/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Checks the hand-authored design casts (design/generate.py, generate3.py, generate4.py)
 * for readability, for the design-direction tests: a small terminal model that
 * replays only what `design/castkit.py` writes (CUP, SGR with 16, 256 and 24-bit
 * colours, DECSTBM, SU, SD, ED),
 * the screen at a cast's settled marks, and WCAG 2 contrast floors per cell
 * (specs/Design-System/TUI-Activity-Design-Directions.md §6, §13, §19):
 *
 * - a letter or digit needs 4.5:1, or the palette's own foreground-on-background
 *   contrast when that is lower; a faint cell 3:1 as xterm.js draws it (the
 *   foreground at half opacity); any other glyph (a mark) 3:1;
 * - no cell is a box-drawing character (U+2500–U+257F);
 * - a block element (▐ ▗ ▄ ▃ …) whose foreground and background are both
 *   surfaces of the frame (some cell's background) is a shape between
 *   surfaces (a soft edge, a rounded corner, a bar's half step), not a mark.
 */

import type { TerminalPalette } from './terminal-palettes';

export type Rgb = [number, number, number];
type Spec = undefined | number | Rgb;

export interface Cell {
  ch: string;
  fg: Spec;
  bg: Spec;
  faint: boolean;
  inverse: boolean;
}

export interface CastHeader {
  width: number;
  height: number;
  /** asciicast v2 theme: the colours a cell without its own is drawn in (true-colour casts). */
  theme?: { fg: string; bg: string };
}

const ESC = String.fromCharCode(27);
const BEL = String.fromCharCode(7);

export const hex = (value: string): Rgb => {
  const v = value.replace('#', '');
  return [0, 2, 4].map(i => parseInt(v.slice(i, i + 2), 16)) as Rgb;
};

/** An xterm 256-colour index: 0–15 stay palette indices; the 6x6x6 cube and the grey ramp as RGB. */
export function xterm256(n: number): number | Rgb {
  if (n < 16) return n;
  if (n >= 232) {
    const v = 8 + 10 * (n - 232);
    return [v, v, v];
  }
  const levels = [0, 95, 135, 175, 215, 255];
  const i = n - 16;
  return [levels[Math.floor(i / 36)]!, levels[Math.floor(i / 6) % 6]!, levels[i % 6]!];
}

/** The cast's header and the screen at each mark whose label is in `labels`. */
export function settledFrames(
  text: string,
  labels: readonly string[],
): { header: CastHeader; frames: { label: string; cells: Cell[][] }[] } {
  const lines = text.split('\n').filter(line => line.trim() !== '');
  const header = JSON.parse(lines[0]!) as CastHeader;
  const blank = (): Cell => ({
    ch: ' ',
    fg: undefined,
    bg: undefined,
    faint: false,
    inverse: false,
  });
  const empty = () => Array.from({ length: header.width }, blank);
  let grid: Cell[][] = Array.from({ length: header.height }, empty);
  let row = 0;
  let col = 0;
  let top = 0;
  let bottom = header.height - 1;
  let attr = { fg: undefined as Spec, bg: undefined as Spec, faint: false, inverse: false };
  const frames: { label: string; cells: Cell[][] }[] = [];
  const re = new RegExp(
    `${ESC}\\[([?0-9;]*)([A-Za-z])|${ESC}\\][^${BEL}]*${BEL}|([^${ESC}])`,
    'gu',
  );
  const scroll = (n: number) => {
    const region = grid.slice(top, bottom + 1);
    const moved =
      n > 0
        ? [...region.slice(n), ...Array.from({ length: n }, empty)]
        : [...Array.from({ length: -n }, empty), ...region.slice(0, region.length + n)];
    grid = [...grid.slice(0, top), ...moved, ...grid.slice(bottom + 1)];
  };
  for (const line of lines.slice(1)) {
    const [, code, data] = JSON.parse(line) as [number, string, string];
    if (code === 'm') {
      if (labels.includes(data)) frames.push({ label: data, cells: grid.map(r => [...r]) });
      continue;
    }
    if (code !== 'o') continue;
    for (const m of data.matchAll(re)) {
      if (m[3] !== undefined) {
        if (row < header.height && col < header.width) grid[row]![col] = { ch: m[3], ...attr };
        col += 1;
        continue;
      }
      if (m[2] === undefined) continue; // OSC
      const params = m[1] ?? '';
      if (params.startsWith('?')) continue; // DEC private modes
      const ps = params === '' ? [] : params.split(';').map(Number);
      switch (m[2]) {
        case 'H':
          row = (ps[0] ?? 1) - 1;
          col = (ps[1] ?? 1) - 1;
          break;
        case 'r':
          top = (ps[0] ?? 1) - 1;
          bottom = (ps[1] ?? header.height) - 1;
          row = 0;
          col = 0;
          break;
        case 'S':
          scroll(ps[0] ?? 1);
          break;
        case 'T':
          scroll(-(ps[0] ?? 1));
          break;
        case 'J':
          grid = grid.map(r => r.map(blank));
          break;
        case 'm': {
          const list = ps.length ? ps : [0];
          for (let i = 0; i < list.length; i++) {
            const p = list[i]!;
            if (p === 0) attr = { fg: undefined, bg: undefined, faint: false, inverse: false };
            else if (p === 2) attr.faint = true;
            else if (p === 22) attr.faint = false;
            else if (p === 7) attr.inverse = true;
            else if (p === 27) attr.inverse = false;
            else if (p >= 30 && p <= 37) attr.fg = p - 30;
            else if (p >= 90 && p <= 97) attr.fg = p - 90 + 8;
            else if (p >= 40 && p <= 47) attr.bg = p - 40;
            else if (p >= 100 && p <= 107) attr.bg = p - 100 + 8;
            else if (p === 39) attr.fg = undefined;
            else if (p === 49) attr.bg = undefined;
            else if ((p === 38 || p === 48) && list[i + 1] === 5) {
              const colour = xterm256(list[i + 2]!);
              if (p === 38) attr.fg = colour;
              else attr.bg = colour;
              i += 2;
            } else if ((p === 38 || p === 48) && list[i + 1] === 2) {
              const colour: Rgb = [list[i + 2]!, list[i + 3]!, list[i + 4]!];
              if (p === 38) attr.fg = colour;
              else attr.bg = colour;
              i += 4;
            }
          }
          break;
        }
        default:
          throw new Error(`unexpected sequence ${JSON.stringify(m[0])}`);
      }
    }
  }
  return { header, frames };
}

function resolve(spec: Spec, fallback: string, palette: TerminalPalette): Rgb {
  if (spec === undefined) return hex(fallback);
  if (typeof spec === 'number') return hex(palette.ansi[spec]!);
  return spec;
}

function colours(cell: Cell, palette: TerminalPalette): { fg: Rgb; bg: Rgb } {
  let fg = resolve(cell.fg, palette.foreground, palette);
  let bg = resolve(cell.bg, palette.background, palette);
  if (cell.inverse) [fg, bg] = [bg, fg];
  if (cell.faint) fg = fg.map((v, i) => Math.round((v + bg[i]!) / 2)) as Rgb;
  return { fg, bg };
}

function luminance([r, g, b]: Rgb): number {
  const lin = (v: number) => {
    const c = v / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

export function contrast(a: Rgb, b: Rgb): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

const key = (c: Rgb) => c.join(',');

/** Cells of a frame that break a rule, as "label palette row:col 'ch' ratio < floor". */
export function failures(cells: Cell[][], palette: TerminalPalette, id: string): string[] {
  const out: string[] = [];
  const baseline = contrast(hex(palette.foreground), hex(palette.background));
  const surfaces = new Set(cells.flat().map(c => key(resolve(c.bg, palette.background, palette))));
  cells.forEach((line, row) =>
    line.forEach((cell, col) => {
      if (cell.ch.trim() === '') return;
      if (/[─-╿]/u.test(cell.ch)) {
        out.push(`${id} ${row}:${col} '${cell.ch}' box drawing`);
        return;
      }
      const { fg, bg } = colours(cell, palette);
      if (/[▀-▟]/u.test(cell.ch) && surfaces.has(key(fg)) && surfaces.has(key(bg))) return;
      const text = /[\p{L}\p{N}]/u.test(cell.ch);
      const floor = cell.faint || !text ? 3 : Math.min(4.5, baseline);
      const ratio = contrast(fg, bg);
      if (ratio < floor - 1e-9) {
        out.push(`${id} ${row}:${col} '${cell.ch}' ${ratio.toFixed(2)} < ${floor.toFixed(2)}`);
      }
    }),
  );
  return out;
}

/** The palette a true-colour cast is drawn with: its header theme, the 16 colours unused. */
export function headerPalette(
  header: CastHeader,
  fallback: TerminalPalette,
): TerminalPalette | undefined {
  if (!header.theme) return undefined;
  return {
    ...fallback,
    label: 'cast theme',
    background: header.theme.bg,
    foreground: header.theme.fg,
  };
}
