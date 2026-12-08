/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Round 3 of the TUI design directions (Nested and Native multiplexer;
 * specs/Design-System/TUI-Activity-Design-Directions.md §16–§21) stays readable
 * and keeps its own rules. Every cast written by `design/generate3.py` is
 * replayed (`../cast-contrast.ts`) and its settled frames (marks `start`,
 * `composer grown`, `rest`, `open`, `sidebar`, `end`) are checked:
 *
 * - the contrast floors of round 2 (text 4.5:1 or the palette's baseline,
 *   faint text and marks 3:1, block elements between two surfaces exempt);
 * - a GUI-theme cast paints every cell: no cell is left on the terminal's
 *   default background (TCT-AREQ3), and it is checked in its own colours
 *   (the cast header's theme); `ansi-dark` / `ansi-light` are checked under
 *   every dark / light terminal palette;
 * - no glyph is East-Asian-ambiguous width (they turn two cells wide in CJK
 *   locales) and every non-ASCII glyph is in the vocabulary table
 *   (`design/vocabulary.json`), so the fallback table covers it;
 * - the composer grows upwards with its bottom edge fixed: its last row is the
 *   same with one line typed and with the grown prompt.
 */

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { gunzipSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';

import { parseAsciicast } from '../cast';
import { failures, headerPalette, settledFrames } from '../cast-contrast';
import { TERMINAL_PALETTES, type TerminalPalette } from '../terminal-palettes';

const DESIGN = join(__dirname, '..', 'design');
const STATIC_MARKS = ['start', 'composer grown', 'rest', 'open', 'sidebar', 'end'];
const GUI = ['graphite', 'nocturne', 'solar-light', 'light'];
const FALLBACK = ['ansi-dark', 'ansi-light'];

const CASTS = [
  ...[...GUI, ...FALLBACK].map(t => `nested/${t}.cast.gz`),
  'nested/graphite-reduced.cast.gz',
  ...[...GUI, ...FALLBACK].map(t => `mux/${t}-160x48.cast.gz`),
  'mux/graphite-160x48-reduced.cast.gz',
  'mux/graphite-120x40.cast.gz',
  'mux/solar-light-120x40.cast.gz',
];

/**
 * Glyphs a TUI commonly reaches for that are East-Asian-ambiguous width (two
 * cells in CJK locales): none may appear. `generate3.py` also asserts that
 * every vocabulary glyph is Neutral (Python's unicodedata).
 */
const AMBIGUOUS = new Set([...'·…•─│━┃●○◆◇■□▀▄█▌▲△▼▽▶◀←→↑↓×±≡※★☆']);

const readGz = (path: string): string => gunzipSync(readFileSync(path)).toString('utf8');
const vocabulary = JSON.parse(readFileSync(join(DESIGN, 'vocabulary.json'), 'utf8')) as {
  glyph: string;
}[];
const KNOWN = new Set(vocabulary.flatMap(v => [...v.glyph.replace(/ /g, '')]));

function palettesFor(file: string, theme: { fg: string; bg: string } | undefined) {
  const all = Object.entries(TERMINAL_PALETTES) as [string, TerminalPalette][];
  if (file.includes('ansi-dark')) return all.filter(([, p]) => !p.light);
  if (file.includes('ansi-light')) return all.filter(([, p]) => p.light);
  const own = theme
    ? headerPalette({ width: 0, height: 0, theme }, TERMINAL_PALETTES['catppuccin-mocha'])
    : undefined;
  return own ? ([['theme', own]] as [string, TerminalPalette][]) : [];
}

describe('TUI design directions 3 (casts)', () => {
  it.each(CASTS)('%s exists, at its size, with its marks', file => {
    const path = join(DESIGN, file);
    expect(existsSync(path), file).toBe(true);
    const cast = parseAsciicast(readGz(path));
    const [cols, rows] = file.includes('160x48') ? [160, 48] : [120, 40];
    expect([cast.cols, cast.rows]).toEqual([cols, rows]);
    const labels = cast.marks.map(m => m.label);
    for (const mark of STATIC_MARKS) expect(labels).toContain(mark);
    expect(readFileSync(path).length).toBeLessThan(160 * 1024);
  });

  it.each(CASTS)('%s: settled frames are readable and use the vocabulary', file => {
    const { header, frames } = settledFrames(readGz(join(DESIGN, file)), STATIC_MARKS);
    expect(frames.map(f => f.label)).toEqual(STATIC_MARKS);
    const palettes = palettesFor(file, header.theme);
    expect(palettes.length).toBeGreaterThan(0);
    const problems: string[] = [];
    for (const frame of frames) {
      for (const [id, palette] of palettes) {
        problems.push(...failures(frame.cells, palette, `${frame.label} ${id}`));
      }
      frame.cells.forEach((line, row) =>
        line.forEach((cell, col) => {
          const where = `${frame.label} ${row}:${col} '${cell.ch}'`;
          if (header.theme && cell.bg === undefined && !cell.inverse) {
            problems.push(`${where} on the terminal's default background`);
          }
          if (AMBIGUOUS.has(cell.ch)) {
            problems.push(`${where} is East-Asian-ambiguous width`);
          }
          if (cell.ch > '~' && !KNOWN.has(cell.ch))
            problems.push(`${where} is not in the vocabulary`);
        }),
      );
    }
    expect([...new Set(problems)].slice(0, 20), `${problems.length} problems`).toEqual([]);
  });

  it.each(CASTS.filter(f => !f.includes('reduced')))(
    '%s: the composer grows upwards, its bottom edge fixed',
    file => {
      const { frames } = settledFrames(readGz(join(DESIGN, file)), ['start', 'composer grown']);
      const [start, grown] = frames.map(f => f.cells);
      const text = (cells: (typeof frames)[number]['cells'], r: number) =>
        cells[r]!.map(c => c.ch).join('');
      const rows = start!.length;
      // The card's bottom row (view switch, chips) does not move ...
      expect(text(grown!, rows - 2)).toEqual(text(start!, rows - 2));
      // ... and the prompt's lines stack upwards above it.
      const promptRows = (cells: typeof start) =>
        cells!.filter(line =>
          line
            .map(c => c.ch)
            .join('')
            .includes('›'),
        ).length;
      expect(promptRows(grown)).toBeGreaterThanOrEqual(promptRows(start));
      const grownText = Array.from({ length: rows }, (_, r) => text(grown!, r)).join('\n');
      expect(grownText).toContain('Add a slugify helper to the project');
    },
  );
});
