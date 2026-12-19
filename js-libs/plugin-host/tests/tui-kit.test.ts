// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `ah-tui-kit` (specs/Design-System/UI-Kit.md § "`ah-tui-kit`: the TUI side";
 * milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M3, "tui-kit output"):
 * the kit writes only the 16-colour SGR indices of TCT-AREQ2's role mapping
 * and the bold, dim and reverse attributes; no line is wider than its width;
 * no control character from the data passes.
 *
 * The property tests run every helper over seeded random input (control
 * characters, escape sequences, wide and combining characters, emoji, random
 * widths); each test writes what it checked to its own log under
 * target/test-logs/tui-kit/ and names the log when it fails.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import {
  ASCII_GLYPHS,
  EMITTED_SGR_PARAMS,
  TONE_SGR,
  TUI_TONES,
  UNICODE_GLYPHS,
  columns,
  displayWidth,
  glyphSet,
  kpis,
  line,
  seg,
  stackedBar,
  stripControls,
  stripSgr,
  themeFromEvent,
  truncate,
  type Segment,
  type TuiTone,
} from '../src/tui-kit.js';

const LOG_DIR = fileURLToPath(new URL('../../../target/test-logs/tui-kit/', import.meta.url));
let logLines: string[] = [];
let logName = '';

beforeEach(ctx => {
  logLines = [];
  logName = ctx.task.name.replace(/[^\w-]+/g, '_');
});
afterEach(ctx => {
  mkdirSync(LOG_DIR, { recursive: true });
  const path = join(LOG_DIR, `${logName}.log`);
  writeFileSync(path, `${logLines.join('\n')}\n`);
  if (ctx.task.result?.state === 'fail') {
    console.error(`log: ${path} (${logLines.join('\n').length} bytes)`);
  }
});
const log = (s: string): void => {
  logLines.push(s);
};

/** A small seeded PRNG (mulberry32), so a failure reproduces. */
function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const NASTY = [
  'a',
  'Z',
  ' ',
  '1',
  '\u001b',
  '\u001b[31m',
  '\u001b]0;title\u0007',
  '\u009b2J',
  '\r',
  '\n',
  '\t',
  '\u0000',
  '\u007f',
  '\u0085',
  '\u202e',
  '\u2066',
  '\u2028',
  '漢',
  '字',
  '한',
  'ｗ',
  'e\u0301',
  '\u0301',
  '⚠\ufe0f',
  '👍',
  '👩\u200d💻',
  '…',
  '█',
];

function randomText(next: () => number, max = 24): string {
  const n = Math.floor(next() * max);
  let s = '';
  for (let i = 0; i < n; i++) s += NASTY[Math.floor(next() * NASTY.length)];
  return s;
}

function randomTone(next: () => number): TuiTone | undefined {
  const i = Math.floor(next() * (TUI_TONES.length + 1));
  return TUI_TONES[i];
}

function randomSegments(next: () => number): Segment[] {
  const n = Math.floor(next() * 6);
  return Array.from({ length: n }, () =>
    seg(randomText(next), randomTone(next), {
      bold: next() < 0.2,
      dim: next() < 0.2,
      reverse: next() < 0.2,
    }),
  );
}

/**
 * Checks one written line: every escape is an SGR sequence whose parameters are
 * all emitted ones, no other control character is present, and the text is at
 * most `width` cells. Returns the parameters seen.
 */
function assertWellFormed(out: string, width: number, what: string): Set<number> {
  const seen = new Set<number>();
  // eslint-disable-next-line no-control-regex
  for (const m of out.matchAll(/\u001b\[([0-9;]*)m/g)) {
    for (const p of (m[1] ?? '').split(';')) {
      const n = Number(p === '' ? 0 : p);
      seen.add(n);
      expect(EMITTED_SGR_PARAMS, `${what}: SGR parameter ${n} in ${JSON.stringify(out)}`).toContain(
        n,
      );
    }
  }
  const text = stripSgr(out);
  const control = /[\p{Cc}\u2028\u2029\u202a-\u202e\u2066-\u2069]/u.exec(text);
  expect(control, `${what}: control character in ${JSON.stringify(out)}`).toBeNull();
  expect(
    displayWidth(text),
    `${what}: ${JSON.stringify(out)} wider than ${width}`,
  ).toBeLessThanOrEqual(Math.max(0, width));
  return seen;
}

describe('tui-kit output', () => {
  it('tui-kit output: tones are TCT-AREQ2 role indices and attributes only', () => {
    // Vacuity guard: every tone is mapped, and the set of colours is exactly the
    // four role colours TCT-AREQ2 gives error, success/accent, warning, primary.
    const colours = new Set<string>();
    for (const tone of TUI_TONES) {
      const params = TONE_SGR[tone].split(';').filter(Boolean);
      for (const p of params) {
        expect(EMITTED_SGR_PARAMS).toContain(Number(p));
        if (Number(p) >= 30) colours.add(p);
      }
      log(`${tone} -> ${TONE_SGR[tone] || '(default)'}`);
    }
    expect([...colours].sort()).toEqual(['31', '32', '33', '34']);
    expect(TONE_SGR.error).toBe('31');
    expect(TONE_SGR.success).toBe('32');
    expect(TONE_SGR.accent).toBe('32');
    expect(TONE_SGR.warning).toBe('33');
    expect(TONE_SGR.active).toBe('34');
    expect(TONE_SGR.muted).toBe('2');
  });

  it('tui-kit output: every helper over random input stays well formed', () => {
    const next = rng(0x5eed);
    const seen = new Set<number>();
    let lines = 0;
    let cut = 0;
    let wide = 0;
    for (let i = 0; i < 3000; i++) {
      const width = Math.floor(next() * 50) - 2;
      const glyphs = next() < 0.5 ? UNICODE_GLYPHS : ASCII_GLYPHS;
      const segments = randomSegments(next);
      const outLine = line(segments, width, { glyphs, pad: next() < 0.3 });
      for (const p of assertWellFormed(outLine, width, `line #${i}`)) seen.add(p);
      lines++;
      if (stripSgr(outLine).includes(glyphs.ellipsis)) cut++;
      if (segments.some(s => displayWidth(s.text) !== [...s.text].length)) wide++;

      const widths = Array.from({ length: 1 + Math.floor(next() * 4) }, () => ({
        width: Math.floor(next() * 14),
        align: next() < 0.5 ? ('right' as const) : ('left' as const),
      }));
      const rowWidth = next() < 0.5 ? undefined : Math.floor(next() * 40);
      const rows = Array.from({ length: 2 }, () =>
        widths.map(() => (next() < 0.5 ? randomText(next) : randomSegments(next))),
      );
      const natural = widths.reduce((s, w) => s + w.width, 0) + (widths.length - 1);
      for (const row of columns(rows, widths, { glyphs, width: rowWidth })) {
        for (const p of assertWellFormed(row, rowWidth ?? natural, `columns #${i}`)) seen.add(p);
        lines++;
      }

      const bar = stackedBar(
        Array.from({ length: Math.floor(next() * 5) }, () => ({
          tone: randomTone(next) ?? 'neutral',
          value: next() < 0.1 ? Number.NaN : Math.floor(next() * 100) - 10,
        })),
        width,
        { glyphs },
      );
      for (const p of assertWellFormed(bar, width, `stackedBar #${i}`)) seen.add(p);
      lines++;

      const strip = kpis(
        Array.from({ length: Math.floor(next() * 5) }, () => ({
          label: randomText(next, 10),
          value: next() < 0.5 ? Math.floor(next() * 1e6) : randomText(next, 8),
          tone: randomTone(next),
        })),
        width,
        { glyphs },
      );
      for (const p of assertWellFormed(strip, width, `kpis #${i}`)) seen.add(p);
      lines++;
    }
    log(
      `lines checked: ${lines}; lines cut with an ellipsis: ${cut}; inputs with wide or zero-width text: ${wide}`,
    );
    log(`SGR parameters seen: ${[...seen].sort((a, b) => a - b).join(',')}`);
    // Anti-vacuity: the run exercised cutting, wide text, and every parameter.
    expect(cut).toBeGreaterThan(100);
    expect(wide).toBeGreaterThan(100);
    expect([...seen].sort((a, b) => a - b)).toEqual([...EMITTED_SGR_PARAMS]);
  }, 60_000);

  it('tui-kit output: control characters never pass (negative control on the raw text)', () => {
    const hostile = 'repo\u001b[2J\u001b]52;c;cHduZWQ=\u0007\u009b31m\r\nname\u202egnp.exe';
    // Negative control: the raw input does carry the sequences the kit removes.
    // eslint-disable-next-line no-control-regex
    expect(/[\u001b\u0007\u009b\r\n\u202e]/.test(hostile)).toBe(true);
    const out = line([seg(hostile, 'error')], 80);
    log(JSON.stringify(out));
    expect(stripSgr(out)).toBe('repo[2J]52;c;cHduZWQ=31mnamegnp.exe');
    expect(stripControls(hostile)).toBe('repo[2J]52;c;cHduZWQ=31mnamegnp.exe');
    // A segment's own text is stripped when it is made, too.
    expect(seg('\u001bX').text).toBe('X');
  });

  it('tui-kit output: widths count wide and combining characters', () => {
    expect(displayWidth('abc')).toBe(3);
    expect(displayWidth('漢字')).toBe(4);
    expect(displayWidth('e\u0301')).toBe(1);
    expect(displayWidth('⚠\ufe0f')).toBe(2);
    expect(displayWidth('👩\u200d💻')).toBe(2);
    expect(truncate('漢字漢字', 5)).toBe('漢字…');
    expect(truncate('漢字漢字', 5, ASCII_GLYPHS)).toBe('漢字~');
    expect(truncate('abcdef', 0)).toBe('');
    expect(line([seg('abc', 'success'), seg('def')], 4)).toBe('\u001b[32mabc\u001b[0m…');
    expect(line([seg('abc', 'success'), seg('d')], 4)).toBe('\u001b[32mabc\u001b[0md');
    expect(line([seg('abcdef', 'error')], 4)).toBe('\u001b[31mabc…\u001b[0m');
  });

  it('tui-kit output: columns align and cut to their widths', () => {
    const rows = columns(
      [
        ['alpha', { text: '12', tone: 'success' }],
        ['a-very-long-name', '3'],
      ],
      [8, { width: 4, align: 'right' }],
    );
    log(rows.map(r => JSON.stringify(r)).join('\n'));
    expect(rows.map(stripSgr)).toEqual(['alpha      12', 'a-very-…    3']);
    expect(rows[0]).toContain('\u001b[32m12\u001b[0m');
    // A row is never wider than the width it is given.
    expect(stripSgr(columns([['alpha', 'beta']], [8, 8], { width: 11 })[0]!)).toBe('alpha    b…');
  });

  it('tui-kit output: stacked bar fills the width in proportion, parts differ by shape', () => {
    const bar = stackedBar(
      [
        { tone: 'success', value: 6 },
        { tone: 'error', value: 3 },
        { tone: 'queued', value: 1 },
      ],
      10,
    );
    log(JSON.stringify(bar));
    expect(stripSgr(bar)).toBe('██████▓▓▓▒');
    expect(bar.startsWith('\u001b[32m')).toBe(true);
    // A tiny part keeps one cell; all zero draws nothing.
    expect(
      stripSgr(
        stackedBar(
          [
            { tone: 'success', value: 1000 },
            { tone: 'error', value: 1 },
          ],
          5,
        ),
      ),
    ).toBe('████▓');
    expect(stackedBar([{ tone: 'success', value: 0 }], 5)).toBe('');
    expect(
      stripSgr(
        stackedBar(
          [
            { tone: 'success', value: 1 },
            { tone: 'error', value: 1 },
          ],
          4,
          { glyphs: ASCII_GLYPHS },
        ),
      ),
    ).toBe('##==');
  });

  it('tui-kit output: kpis drop whole items that do not fit', () => {
    const items = [
      { label: 'repos', value: 12 },
      { label: 'failing', value: 2, tone: 'error' as const },
      { label: 'queued', value: 40, tone: 'queued' as const },
    ];
    expect(stripSgr(kpis(items, 80))).toBe('repos 12  failing 2  queued 40');
    expect(stripSgr(kpis(items, 22))).toBe('repos 12  failing 2');
    expect(stripSgr(kpis(items, 7))).toBe('repos …');
    expect(stripSgr(kpis(items, 4))).toBe('rep…');
    expect(kpis(items, 80)).toContain('\u001b[31;1m2\u001b[0m');
  });

  it('tui-kit output: the theme event selects the glyph set', () => {
    expect(themeFromEvent({ base: 'light', depth: 'none', glyphs: 'ascii' })).toEqual({
      base: 'light',
      depth: 'none',
      glyphs: ASCII_GLYPHS,
    });
    // A plugin that never got the event, or got junk, renders as before.
    expect(themeFromEvent(undefined)).toEqual({
      base: 'dark',
      depth: 'truecolor',
      glyphs: UNICODE_GLYPHS,
    });
    expect(themeFromEvent('dark').glyphs).toBe(UNICODE_GLYPHS);
    expect(glyphSet('ascii')).toBe(ASCII_GLYPHS);
    // The ASCII set writes nothing non-ASCII.
    for (const value of Object.values(ASCII_GLYPHS)) {
      for (const g of [value].flat()) expect(/^[\x20-\x7e]*$/.test(String(g))).toBe(true);
    }
  });
});
