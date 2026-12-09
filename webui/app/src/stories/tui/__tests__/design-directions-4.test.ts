/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Round 4 of the TUI design directions (Nested and Native multiplexer;
 * specs/Design-System/TUI-Activity-Design-Directions.md §23–§28). Every cast
 * written by `design/generate4.py` is replayed (`../cast-contrast.ts`) and its
 * settled frames are checked as round 3's are (contrast floors, every cell
 * painted in a theme with its own colours, no East-Asian-ambiguous glyph but
 * Dock's bullet, no half-cell edge on a surface,
 * every non-ASCII glyph in `design/vocabulary4.json`, the composer growing
 * upwards with its send line fixed). The fallback ladder is checked on the
 * bytes: the ASCII rung writes no non-ASCII character, the no-colour rung no
 * colour SGR, the 256-colour rung no 24-bit colour, and nothing blinks.
 */

// cspell:words Asciicast

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { gunzipSync } from 'node:zlib';
import { describe, expect, it } from 'vitest';

import { parseAsciicast } from '../cast';
import { failures, headerPalette, settledFrames } from '../cast-contrast';
import { TERMINAL_PALETTES, type TerminalPalette } from '../terminal-palettes';

const DESIGN = join(__dirname, '..', 'design');
const STATIC_MARKS = [
  'start',
  'composer grown',
  'question',
  'dock several',
  'menu',
  'pinned',
  'open',
  'hex dump',
  'sidebar',
  'answer form',
  'sidebar toggled',
  'end',
];
const NAMES = [
  'graphite',
  'nocturne',
  'solar-light',
  'light',
  'ansi-dark',
  'ansi-light',
  'graphite-reduced',
  'graphite-256',
  'mono',
  'ascii',
];

const CASTS = [
  ...NAMES.map(n => `nested4/${n}.cast.gz`),
  ...NAMES.map(n => `mux4/${n}-160x48.cast.gz`),
  'mux4/graphite-120x40.cast.gz',
  'mux4/solar-light-120x40.cast.gz',
];

/**
 * East-Asian-ambiguous glyphs a TUI commonly reaches for (two cells in CJK
 * locales). Dock's bullet `◆` is the one allowed: it takes its ASCII form under
 * a CJK locale (§24).
 */
const AMBIGUOUS = new Set([...'·…•─│━┃●○◇■□▀▄█▌▲△▼▽▶◀←→↑↓×±≡※★☆']);
/** Half-cell blocks: only the top bar's waterline may use one; surfaces have square ends. */
const HALF_CELLS = new Set([...'▗▖▝▘▐▌▀▄']);

const readGz = (path: string): string => gunzipSync(readFileSync(path)).toString('utf8');
const vocabulary = JSON.parse(readFileSync(join(DESIGN, 'vocabulary4.json'), 'utf8')) as {
  glyph: string;
}[];
const KNOWN = new Set(vocabulary.flatMap(v => [...v.glyph.replace(/ /g, '')]));

function palettesFor(file: string, theme: { fg: string; bg: string } | undefined) {
  const all = Object.entries(TERMINAL_PALETTES) as [string, TerminalPalette][];
  if (file.includes('ansi-dark') || file.includes('/ascii')) return all.filter(([, p]) => !p.light);
  if (file.includes('ansi-light')) return all.filter(([, p]) => p.light);
  if (file.includes('/mono')) return all;
  const own = theme
    ? headerPalette({ width: 0, height: 0, theme }, TERMINAL_PALETTES['catppuccin-mocha'])
    : undefined;
  return own ? ([['theme', own]] as [string, TerminalPalette][]) : [];
}

/** The output bytes of a cast (its "o" events), without the header. */
function output(text: string): string {
  return text
    .split('\n')
    .slice(1)
    .filter(line => line.trim() !== '')
    .map(line => JSON.parse(line) as [number, string, string])
    .filter(([, code]) => code === 'o')
    .map(([, , data]) => data)
    .join('');
}

/** Every SGR's parameters, with the colour sub-parameters of 38/48 grouped with their selector. */
function sgrParams(data: string): string[] {
  const out: string[] = [];
  const esc = String.fromCharCode(27);
  for (const m of data.matchAll(new RegExp(`${esc}\\[([0-9;]*)m`, 'g'))) {
    const ps = (m[1] || '0').split(';');
    for (let i = 0; i < ps.length; i++) {
      const p = ps[i]!;
      if ((p === '38' || p === '48') && ps[i + 1] === '5') {
        out.push(`${p};5;${ps[i + 2]}`);
        i += 2;
      } else if ((p === '38' || p === '48') && ps[i + 1] === '2') {
        out.push(`${p};2;${ps.slice(i + 2, i + 5).join(';')}`);
        i += 4;
      } else out.push(p);
    }
  }
  return out;
}

describe('TUI design directions 4 (casts)', () => {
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
          if (AMBIGUOUS.has(cell.ch)) problems.push(`${where} is East-Asian-ambiguous width`);
          if (row > 0 && HALF_CELLS.has(cell.ch)) problems.push(`${where} is a half-cell edge`);
          if (cell.ch > '~' && !KNOWN.has(cell.ch)) {
            problems.push(`${where} is not in the vocabulary`);
          }
        }),
      );
    }
    expect([...new Set(problems)].slice(0, 20), `${problems.length} problems`).toEqual([]);
  });

  it.each(CASTS.filter(f => !f.includes('reduced')))(
    '%s: the composer grows upwards, its send line fixed',
    file => {
      const { frames } = settledFrames(readGz(join(DESIGN, file)), ['start', 'composer grown']);
      const [start, grown] = frames.map(f => f.cells.map(line => line.map(c => c.ch).join('')));
      const sendRow = (lines: string[]) => lines.findIndex(line => /Send[^A-Za-z]*$/.test(line));
      expect(sendRow(start!)).toBeGreaterThan(0);
      expect(sendRow(grown!)).toEqual(sendRow(start!));
      const promptTop = (lines: string[]) => lines.findIndex(line => /^ *[›>] /.test(line));
      expect(promptTop(grown!)).toBeLessThan(sendRow(grown!));
      expect(grown!.join('\n')).toContain('Add a slugify helper to the project');
    },
  );

  it.each(CASTS.filter(f => f.includes('120x40')))(
    '%s: a hidden sessions sidebar is a rail whose row shows its label on hover (TWK-AREQ6)',
    file => {
      const { header, frames } = settledFrames(readGz(join(DESIGN, file)), ['start', 'rail label']);
      const [start, hover] = frames.map(f => f.cells.map(line => line.map(c => c.ch).join('')));
      // The rail: four columns, one mark every other row from row 3, nothing else.
      const rail = start!.slice(3, 12).map(line => line.slice(0, 4));
      expect(
        rail.filter((_, i) => i % 2 === 0).every(cell => /^ \S {2}$/.test(cell)),
        rail.join('|'),
      ).toBe(true);
      expect(
        rail.filter((_, i) => i % 2 === 1).every(cell => cell.trim() === ''),
        rail.join('|'),
      ).toBe(true);
      expect(start![9]).not.toContain('feat/parser-errors');
      // The pointer on the fourth row: its name and state beside the rail.
      expect(hover![9]!.slice(4)).toMatch(/^ feat\/parser-errors · failed /);
      const problems: string[] = [];
      for (const [id, palette] of palettesFor(file, header.theme)) {
        problems.push(...failures(frames[1]!.cells, palette, `rail label ${id}`));
      }
      expect(problems.slice(0, 10)).toEqual([]);
    },
  );

  it.each(CASTS)('%s: the fallback ladder holds in its bytes', file => {
    const data = output(readGz(join(DESIGN, file)));
    const params = sgrParams(data);
    // Nothing blinks (SGR 5 or 6) at any rung.
    expect(params.filter(p => p === '5' || p === '6')).toEqual([]);
    if (file.includes('/ascii')) {
      const wide = [...data].filter(ch => ch.codePointAt(0)! > 0x7e);
      expect([...new Set(wide)]).toEqual([]);
    }
    if (file.includes('/mono')) {
      const colour = params.filter(p => {
        if (p.startsWith('38;') || p.startsWith('48;')) return true;
        const n = Number(p);
        return (n >= 30 && n <= 37) || (n >= 40 && n <= 47) || (n >= 90 && n <= 97) || n >= 100;
      });
      expect([...new Set(colour)]).toEqual([]);
    }
    if (file.includes('-256')) {
      expect(params.filter(p => p.includes(';2;'))).toEqual([]);
      expect(params.some(p => p.includes(';5;'))).toBe(true);
    }
  });
});
