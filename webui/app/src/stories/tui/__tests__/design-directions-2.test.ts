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
 * - a block element (▄ ▀ ▃ …) is a mark, unless its foreground and background
 *   are both surfaces of the frame (a soft edge between two surfaces).
 *
 * The replay and the rules live in `../cast-contrast.ts`, shared with round 3.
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
import { failures, settledFrames } from '../cast-contrast';
import { TERMINAL_PALETTES, type TerminalPalette } from '../terminal-palettes';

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
  'pi',
  'kimi',
  'muse',
  'codebuddy',
  'kilo',
  'cline',
  'omp',
  'maki',
  'forge',
  'jcode',
  'nanocoder',
  'reasonix',
  'aider',
  'vibe',
  'command-code',
  'junie',
  'letta',
  'every-code',
];

const readGz = (path: string): string => gunzipSync(readFileSync(path)).toString('utf8');

function palettesFor(variant: string): [string, TerminalPalette][] {
  const all = Object.entries(TERMINAL_PALETTES) as [string, TerminalPalette][];
  if (variant === 'ansi-dark') return all.filter(([, p]) => !p.light);
  if (variant === 'ansi-light') return all.filter(([, p]) => p.light);
  return all.filter(([id]) => id === variant);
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
      const { frames } = settledFrames(readGz(join(DESIGN, c.file)), STATIC_MARKS);
      expect(frames.map(f => f.label)).toEqual(STATIC_MARKS);
      const problems: string[] = [];
      for (const frame of frames) {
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
