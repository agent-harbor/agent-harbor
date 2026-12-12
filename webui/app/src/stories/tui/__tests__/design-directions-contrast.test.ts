/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The TUI design-direction mockups (specs/Design-System/TUI-Activity-Design-Directions.md)
 * stay readable: every non-space cell's foreground against its background,
 * by WCAG 2 contrast, under each terminal palette the mockup can meet.
 *
 * - A `catppuccin-mocha` mockup paints RGB colours: checked as it is.
 * - A `terminal-dark` / `terminal-light` mockup paints ANSI-16 colours only:
 *   checked under every dark / light palette of terminal-palettes.ts (the
 *   TUI picks the dark or light mapping from the terminal's background).
 *
 * Classes: a letter or digit is text and needs 4.5:1, or the palette's own
 * foreground-on-background contrast when that is lower (Solarized's is 4.1
 * and 4.75: nothing painted in the default colours can beat it). A cell with
 * the faint attribute is secondary text and needs 3:1, measured as xterm.js
 * draws it (the foreground at half opacity). Any other glyph (a mark such as
 * ● ⎿ ▸ ✻ ❯ or punctuation) is a non-text mark and needs 3:1.
 */

import { describe, expect, it } from 'vitest';

import { TERMINAL_PALETTES, type TerminalPalette } from '../terminal-palettes';

const MOCKUPS = import.meta.glob('../design/*/*.ansi', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

type Rgb = [number, number, number];

const ESC = String.fromCharCode(27);

interface Cell {
  ch: string;
  fg: Rgb;
  bg: Rgb;
  faint: boolean;
  row: number;
  col: number;
}

const hex = (value: string): Rgb => {
  const v = value.replace('#', '');
  return [0, 2, 4].map(i => parseInt(v.slice(i, i + 2), 16)) as Rgb;
};

function xterm256(n: number, palette: TerminalPalette): Rgb {
  if (n < 16) return hex(palette.ansi[n]!);
  if (n < 232) {
    const steps = [0, 95, 135, 175, 215, 255];
    const i = n - 16;
    return [steps[Math.floor(i / 36)]!, steps[Math.floor(i / 6) % 6]!, steps[i % 6]!];
  }
  const g = 8 + (n - 232) * 10;
  return [g, g, g];
}

/** The cells of a frame as a terminal with `palette` draws them. */
function frameCells(ansi: string, palette: TerminalPalette): Cell[] {
  const cells: Cell[] = [];
  ansi.split('\n').forEach((line, row) => {
    let fg: Rgb | undefined;
    let bg: Rgb | undefined;
    let faint = false;
    let inverse = false;
    let col = 0;
    const re = new RegExp(`${ESC}\\[([0-9;]*)m|([^${ESC}])`, 'gu');
    for (const m of line.matchAll(re)) {
      if (m[1] !== undefined) {
        const ps = m[1] === '' ? [0] : m[1].split(';').map(Number);
        for (let i = 0; i < ps.length; i++) {
          const p = ps[i]!;
          if (p === 0) {
            fg = bg = undefined;
            faint = inverse = false;
          } else if (p === 2) faint = true;
          else if (p === 22) faint = false;
          else if (p === 7) inverse = true;
          else if (p === 27) inverse = false;
          else if (p >= 30 && p <= 37) fg = hex(palette.ansi[p - 30]!);
          else if (p >= 90 && p <= 97) fg = hex(palette.ansi[p - 90 + 8]!);
          else if (p >= 40 && p <= 47) bg = hex(palette.ansi[p - 40]!);
          else if (p >= 100 && p <= 107) bg = hex(palette.ansi[p - 100 + 8]!);
          else if (p === 39) fg = undefined;
          else if (p === 49) bg = undefined;
          else if (p === 38 || p === 48) {
            const colour: Rgb =
              ps[i + 1] === 5
                ? xterm256(ps[i + 2]!, palette)
                : [ps[i + 2]!, ps[i + 3]!, ps[i + 4]!];
            i += ps[i + 1] === 5 ? 2 : 4;
            if (p === 38) fg = colour;
            else bg = colour;
          }
        }
      } else {
        let f = fg ?? hex(palette.foreground);
        let b = bg ?? hex(palette.background);
        if (inverse) [f, b] = [b, f];
        if (faint) f = f.map((v, i) => Math.round((v + b[i]!) / 2)) as Rgb;
        cells.push({ ch: m[2]!, fg: f, bg: b, faint, row, col });
        col += 1;
      }
    }
  });
  return cells;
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

const palettesFor = (theme: string): [string, TerminalPalette][] => {
  const all = Object.entries(TERMINAL_PALETTES) as [string, TerminalPalette][];
  if (theme === 'terminal-dark') return all.filter(([, p]) => !p.light);
  if (theme === 'terminal-light') return all.filter(([, p]) => p.light);
  return all.filter(([id]) => id === theme);
};

const entries = Object.entries(MOCKUPS).map(([path, ansi]) => {
  const [, direction, screen, theme] =
    /design\/([^/]+)\/([a-z]+)-([a-z-]+)\.ansi$/.exec(path) ?? [];
  return { path, direction: direction!, screen: screen!, theme: theme!, ansi };
});

describe('TUI design-direction mockups', () => {
  it('has the three directions, each with rest, open and turn in mocha and terminal-dark', () => {
    for (const direction of ['gutter', 'feed', 'slabs']) {
      for (const screen of ['rest', 'open', 'turn']) {
        for (const theme of ['catppuccin-mocha', 'terminal-dark']) {
          expect(
            entries.some(
              e => e.direction === direction && e.screen === screen && e.theme === theme,
            ),
            `${direction}/${screen}-${theme}.ansi`,
          ).toBe(true);
        }
      }
    }
  });

  it.each(entries.map(e => [e.path.replace('../design/', ''), e] as const))(
    '%s is 120x36 with no box-drawing border',
    (_name, entry) => {
      const cells = frameCells(entry.ansi, TERMINAL_PALETTES['catppuccin-mocha']);
      const rows = new Set(cells.map(c => c.row));
      expect(rows.size).toBe(36);
      for (const row of rows) expect(cells.filter(c => c.row === row)).toHaveLength(120);
      const borders = cells.filter(c => /[─-╿]/u.test(c.ch));
      expect(borders.map(c => `${c.row}:${c.col} ${c.ch}`)).toEqual([]);
    },
  );

  it.each(entries.map(e => [e.path.replace('../design/', ''), e] as const))(
    '%s meets the contrast floors under every palette it can meet',
    (_name, entry) => {
      const failures: string[] = [];
      const palettes = palettesFor(entry.theme);
      expect(palettes.length).toBeGreaterThan(0);
      for (const [id, palette] of palettes) {
        const baseline = contrast(hex(palette.foreground), hex(palette.background));
        for (const cell of frameCells(entry.ansi, palette)) {
          if (cell.ch.trim() === '') continue;
          const text = /[\p{L}\p{N}]/u.test(cell.ch);
          const floor = cell.faint || !text ? 3 : Math.min(4.5, baseline);
          const ratio = contrast(cell.fg, cell.bg);
          if (ratio < floor - 1e-9) {
            failures.push(
              `${id} ${cell.row}:${cell.col} '${cell.ch}' ${ratio.toFixed(2)} < ${floor.toFixed(2)}`,
            );
          }
        }
      }
      expect(failures.slice(0, 20), `${failures.length} cells`).toEqual([]);
    },
  );
});
