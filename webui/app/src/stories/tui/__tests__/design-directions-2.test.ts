/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The second round of TUI design directions (Tide, Ribbon, Dock;
 * specs/Design-System/TUI-Activity-Design-Directions.md §8–§12) stay readable.
 * Their casts are replayed through a small terminal model (only the sequences
 * `design/castkit.py` writes: CUP, SGR, DECSTBM, SU, SD, ED) and every settled
 * frame (the cast's `welcome`, `rest`, `open` and `end` marks) is checked as
 * `design-directions-contrast.test.ts` checks the first round's mockups:
 *
 * - a letter or digit needs 4.5:1, or the palette's own foreground-on-background
 *   contrast when that is lower; a faint cell 3:1 as xterm.js draws it (the
 *   foreground at half opacity); any other glyph (a mark) 3:1;
 * - no cell is a box-drawing character;
 * - a block element (▄ ▀ ▃ …) is a mark, unless it is a surface's soft edge:
 *   its colour is the surface under the cell above or below it.
 *
 * A cast named after a terminal palette paints truecolor roles derived from
 * that palette and is checked under it; `ansi-dark` / `ansi-light` paint
 * ANSI colours only and are checked under every dark / light palette.
 * Transient frames (fades, glints, a scanner mid-sweep) are not checked.
 */

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { gunzipSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';

import { parseAsciicast } from '../cast';
import { TERMINAL_PALETTES, type TerminalPalette } from '../terminal-palettes';

type Rgb = [number, number, number];
type Spec = undefined | number | Rgb;

interface Cell {
  ch: string;
  fg: Spec;
  bg: Spec;
  faint: boolean;
  inverse: boolean;
}

const ESC = String.fromCharCode(27);
const BEL = String.fromCharCode(7);
const DESIGN = join(__dirname, '..', 'design');
const NATIVE = join(__dirname, '..', 'native-casts');

const DIRECTIONS = ['tide', 'ribbon', 'dock'] as const;
const VARIANTS = [
  'catppuccin-mocha',
  'catppuccin-latte',
  'solarized-dark',
  'solarized-light',
  'xterm',
  'ansi-dark',
  'ansi-light',
] as const;
const REDUCED = ['catppuccin-mocha', 'ansi-dark'] as const;
const STATIC_MARKS = ['welcome', 'rest', 'open', 'end'];
const NATIVE_AGENTS = [
  'grok',
  'opencode',
  'crush',
  'claude',
  'codex',
  'copilot',
  'gemini',
  'goose',
  'cursor',
  'qwen',
  'minimax',
  'amp',
];

const readGz = (path: string): string => gunzipSync(readFileSync(path)).toString('utf8');

const hex = (value: string): Rgb => {
  const v = value.replace('#', '');
  return [0, 2, 4].map(i => parseInt(v.slice(i, i + 2), 16)) as Rgb;
};

/** The settled frames of a cast: the screen at each static mark. */
function settledFrames(text: string): { label: string; cells: Cell[][] }[] {
  const lines = text.split('\n').filter(line => line.trim() !== '');
  const head = JSON.parse(lines[0]!) as { width: number; height: number };
  const blank = (): Cell => ({
    ch: ' ',
    fg: undefined,
    bg: undefined,
    faint: false,
    inverse: false,
  });
  let grid: Cell[][] = Array.from({ length: head.height }, () =>
    Array.from({ length: head.width }, blank),
  );
  let row = 0;
  let col = 0;
  let top = 0;
  let bottom = head.height - 1;
  let attr = { fg: undefined as Spec, bg: undefined as Spec, faint: false, inverse: false };
  const frames: { label: string; cells: Cell[][] }[] = [];
  const re = new RegExp(
    `${ESC}\\[([?0-9;]*)([A-Za-z])|${ESC}\\][^${BEL}]*${BEL}|([^${ESC}])`,
    'gu',
  );
  const scroll = (n: number) => {
    const region = grid.slice(top, bottom + 1);
    const empty = () => Array.from({ length: head.width }, blank);
    const moved =
      n > 0
        ? [...region.slice(n), ...Array.from({ length: n }, empty)]
        : [...Array.from({ length: -n }, empty), ...region.slice(0, region.length + n)];
    grid = [...grid.slice(0, top), ...moved, ...grid.slice(bottom + 1)];
  };
  for (const line of lines.slice(1)) {
    const [, code, data] = JSON.parse(line) as [number, string, string];
    if (code === 'm') {
      if (STATIC_MARKS.includes(data)) frames.push({ label: data, cells: grid.map(r => [...r]) });
      continue;
    }
    if (code !== 'o') continue;
    for (const m of data.matchAll(re)) {
      if (m[3] !== undefined) {
        if (row < head.height && col < head.width) grid[row]![col] = { ch: m[3], ...attr };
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
          bottom = (ps[1] ?? head.height) - 1;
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
            else if ((p === 38 || p === 48) && list[i + 1] === 2) {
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
  return frames;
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

function contrast(a: Rgb, b: Rgb): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

const same = (a: Rgb, b: Rgb) => a.every((v, i) => v === b[i]);

function palettesFor(variant: string): [string, TerminalPalette][] {
  const all = Object.entries(TERMINAL_PALETTES) as [string, TerminalPalette][];
  if (variant === 'ansi-dark') return all.filter(([, p]) => !p.light);
  if (variant === 'ansi-light') return all.filter(([, p]) => p.light);
  return all.filter(([id]) => id === variant);
}

/** Cells under their floor, as "palette row:col 'ch' ratio < floor". */
function failures(cells: Cell[][], palette: TerminalPalette, id: string): string[] {
  const out: string[] = [];
  const baseline = contrast(hex(palette.foreground), hex(palette.background));
  cells.forEach((line, row) =>
    line.forEach((cell, col) => {
      if (cell.ch.trim() === '') return;
      const { fg, bg } = colours(cell, palette);
      if (/[▀-▟]/u.test(cell.ch)) {
        const above = cells[row - 1]?.[col];
        const below = cells[row + 1]?.[col];
        // The surface a neighbour sits on (before reverse video, so a cursor on a sheet counts).
        const surface = (c: Cell) => resolve(c.bg, palette.background, palette);
        const edge = [above, below].some(c => c && same(surface(c), fg));
        if (edge) return;
      }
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

const casts = DIRECTIONS.flatMap(direction => [
  ...VARIANTS.map(variant => ({ direction, variant, file: `${direction}/${variant}.cast.gz` })),
  ...REDUCED.map(variant => ({
    direction,
    variant,
    file: `${direction}/${variant}-reduced.cast.gz`,
  })),
]);

describe('TUI design directions 2 (casts)', () => {
  it.each(casts.map(c => [c.file, c] as const))('%s exists, 120x40, with its marks', (_f, c) => {
    const url = join(DESIGN, c.file);
    expect(existsSync(url), c.file).toBe(true);
    const cast = parseAsciicast(readGz(url));
    expect([cast.cols, cast.rows]).toEqual([120, 40]);
    const labels = cast.marks.map(m => m.label);
    for (const mark of STATIC_MARKS) expect(labels).toContain(mark);
    const times = cast.events.map(e => e.t);
    expect(times).toEqual([...times].sort((a, b) => a - b));
    // Gzipped, a cast stays small enough to sit in the repository.
    expect(readFileSync(url).length).toBeLessThan(80 * 1024);
  });

  it.each(casts.map(c => [c.file, c] as const))(
    '%s: settled frames meet the contrast floors, no box drawing',
    (_f, c) => {
      const frames = settledFrames(readGz(join(DESIGN, c.file)));
      expect(frames.map(f => f.label)).toEqual(STATIC_MARKS);
      const problems: string[] = [];
      for (const frame of frames) {
        const boxes = frame.cells.flatMap((line, row) =>
          line.flatMap((cell, col) =>
            /[─-╿]/u.test(cell.ch) ? [`${frame.label} ${row}:${col} ${cell.ch}`] : [],
          ),
        );
        problems.push(...boxes);
        for (const [id, palette] of palettesFor(c.variant)) {
          problems.push(...failures(frame.cells, palette, `${frame.label} ${id}`));
        }
      }
      expect(problems.slice(0, 20), `${problems.length} cells`).toEqual([]);
    },
  );
});

describe('native agent casts', () => {
  it.each(NATIVE_AGENTS.flatMap(a => [`${a}.cast.gz`, `${a}-idle.cast.gz`]))(
    '%s is a 120x40 asciicast',
    file => {
      const cast = parseAsciicast(readGz(join(NATIVE, file)));
      expect([cast.cols, cast.rows]).toEqual([120, 40]);
      expect(cast.events.length).toBeGreaterThan(10);
    },
  );
});
