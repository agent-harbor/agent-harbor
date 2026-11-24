/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Every theme's tokens (specs/Design-System/Themes.md) meet the contrast
 * rules of the design system (WUI-HF-4, WUI-HF-5): read from app.css's theme
 * blocks (`:root`, `:root.light`, `:root[data-theme='<id>']`), resolved the
 * way the browser cascades them for that theme (the dark block, then the
 * light block for a light-based theme, then the theme's own block), and
 * measured with the WCAG 2 contrast ratio.
 *
 * - text (primary, secondary, muted, heading; the brand as a link) >= 4.5:1 on
 *   every surface it is drawn on: page, section, card, elevated, overlay,
 *   popup, hover and input;
 * - the status words (`--status-<state>-text`) >= 4.5:1 on those surfaces,
 *   the dots and rings (`--status-<state>`) >= 3:1, and the coloured states
 *   distinct hues;
 * - UI boundaries (the control edge, the popup edge, the focus/brand ring)
 *   >= 3:1 on the surfaces they separate;
 * - the accents that carry text (questions, the manager, the command line,
 *   the terminal, text on the brand fill) >= 4.5:1, the lanes >= 3:1.
 *
 * It also holds each added theme to the whole token set: its block sets
 * every token the dark block sets, so no token leaks from the base theme.
 *
 * @vitest-environment node
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

import { THEMES, type ThemeInfo } from '@agent-harbor/webui-shared/lib/themes';

const CSS = readFileSync(resolve(__dirname, '../app.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

type Tokens = Record<string, string>;

/** The custom properties of every top-level rule whose selector is exactly `selector`. */
function tokensOf(selector: string): Tokens | null {
  const tokens: Tokens = {};
  let found = false;
  let depth = 0;
  let start = 0;
  for (let i = 0; i < CSS.length; i++) {
    const ch = CSS[i];
    if (ch === '{') {
      if (depth === 0) {
        const head = CSS.slice(start, i).trim();
        if (head.replace(/"/g, "'") === selector) {
          found = true;
          const end = CSS.indexOf('}', i);
          for (const decl of CSS.slice(i + 1, end).split(';')) {
            const m = /^\s*(--[\w-]+)\s*:\s*([\s\S]+?)\s*$/.exec(decl);
            if (m) tokens[m[1]!] = m[2]!;
          }
        }
      }
      depth++;
    } else if (ch === '}') {
      depth--;
      if (depth === 0) start = i + 1;
    } else if (ch === ';' && depth === 0) {
      start = i + 1;
    }
  }
  return found ? tokens : null;
}

const DARK = tokensOf(':root')!;
const LIGHT = tokensOf(':root.light')!;
const blockSelector = (theme: ThemeInfo) => `:root[data-theme='${theme.id}']`;

/** The tokens in effect for a theme, as the cascade gives them. */
function effectiveTokens(theme: ThemeInfo): Tokens {
  const own =
    theme.id === 'dark' || theme.id === 'light' ? {} : (tokensOf(blockSelector(theme)) ?? {});
  return { ...DARK, ...(theme.base === 'light' ? LIGHT : {}), ...own };
}

function resolveVar(tokens: Tokens, value: string, seen: string[] = []): string {
  return value.replace(
    /var\((--[\w-]+)\s*(?:,\s*([^)]*))?\)/g,
    (_, name: string, fallback?: string) => {
      if (seen.includes(name)) throw new Error(`cycle through ${name}`);
      const next = tokens[name] ?? fallback;
      if (next === undefined) throw new Error(`${name} is not defined`);
      return resolveVar(tokens, next, [...seen, name]);
    },
  );
}

type Rgb = [number, number, number];

/** An opaque sRGB colour: #rgb, #rrggbb, or rgb()/rgba() with alpha 1. */
function parseColour(value: string): Rgb {
  const v = value.trim().toLowerCase();
  let m = /^#([0-9a-f]{3})$/.exec(v);
  if (m) return [...m[1]!].map(c => parseInt(c + c, 16)) as Rgb;
  m = /^#([0-9a-f]{6})(ff)?$/.exec(v);
  if (m) return [0, 2, 4].map(i => parseInt(m![1]!.slice(i, i + 2), 16)) as Rgb;
  m = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)\s*(?:[,/]\s*([\d.]+%?))?\s*\)$/.exec(v);
  if (m && (m[4] === undefined || Number.parseFloat(m[4]) === 1 || m[4] === '100%')) {
    return [Number(m[1]), Number(m[2]), Number(m[3])];
  }
  throw new Error(`not an opaque colour: ${value}`);
}

function channel(c: number): number {
  const s = c / 255;
  return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
}

function luminance([r, g, b]: Rgb): number {
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function contrast(a: Rgb, b: Rgb): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

/** OKLab (Björn Ottosson), for the distance between two hues. */
function oklab(rgb: Rgb): [number, number, number] {
  const [r, g, b] = rgb.map(channel) as Rgb;
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

const SURFACES = [
  '--surface-page',
  '--surface-section',
  '--surface-card',
  '--surface-elevated',
  '--surface-overlay',
  '--surface-popup',
  '--surface-hover',
  '--surface-input',
];
/** Where the status chips, dots and rings sit. */
const STATUS_SURFACES = [
  '--surface-page',
  '--surface-section',
  '--surface-card',
  '--surface-popup',
  '--surface-hover',
];
/** The surfaces a control, a popup or a focus ring is drawn on or against. */
const BOUNDARY_SURFACES = [
  '--surface-page',
  '--surface-section',
  '--surface-card',
  '--surface-popup',
  '--surface-input',
];
const TEXT = ['--text-primary', '--text-secondary', '--text-muted', '--text-heading'];
const STATES = [
  'active',
  'queued',
  'waiting',
  'warning',
  'error',
  'success',
  'paused',
  'skipped',
  'neutral',
];
/** The states with a hue of their own (paused, skipped and neutral are greys). */
const HUED_STATES = ['active', 'queued', 'waiting', 'warning', 'error', 'success'];
const CMD_TEXT = [
  '--cmd-flag',
  '--cmd-string',
  '--cmd-path',
  '--cmd-op',
  '--cmd-var',
  '--cmd-redir',
];
const LANES = Array.from({ length: 12 }, (_, i) => `--lane-${i + 1}`);
/** The `:root` tokens that are layout, not colour: the same in every theme. */
const NOT_THEMED = /^--(card-|content-|center-column-|window-)/;

/** The minimum OKLab distance between two status hues. */
const MIN_HUE_DISTANCE = 0.08;

type Pair = [fg: string, bg: string, min: number];

function pairs(): Pair[] {
  const out: Pair[] = [];
  const all = (fgs: string[], bgs: string[], min: number) => {
    for (const fg of fgs) for (const bg of bgs) out.push([fg, bg, min]);
  };
  all(TEXT, SURFACES, 4.5);
  all(
    ['--brand-primary'],
    ['--surface-page', '--surface-section', '--surface-card', '--surface-popup'],
    4.5,
  );
  all(['--text-inverse'], ['--brand-primary'], 4.5);
  all(
    STATES.map(s => `--status-${s}-text`),
    STATUS_SURFACES,
    4.5,
  );
  all(
    STATES.map(s => `--status-${s}`),
    STATUS_SURFACES,
    3,
  );
  all(['--border-interactive', '--border-popup', '--brand-primary'], BOUNDARY_SURFACES, 3);
  all(['--question-fg'], ['--surface-page', '--surface-section', '--surface-card'], 4.5);
  all(['--question-edge'], ['--surface-page', '--surface-section'], 3);
  all(['--manager-accent'], ['--surface-section', '--surface-popup'], 4.5);
  all(CMD_TEXT, ['--surface-page', '--surface-section', '--surface-card'], 4.5);
  all(['--terminal-fg'], ['--terminal-bg'], 4.5);
  all(LANES, ['--surface-section'], 3);
  return out;
}

describe('themes', () => {
  it('every registered theme has its block, and every block a registered theme', () => {
    for (const theme of THEMES) {
      if (theme.id === 'dark' || theme.id === 'light') continue;
      expect(tokensOf(blockSelector(theme)), theme.id).not.toBeNull();
    }
    const keyed = [...CSS.matchAll(/:root\[data-theme=['"]([\w-]+)['"]\]\s*\{/g)].map(m => m[1]);
    for (const id of keyed)
      expect(
        THEMES.map(t => t.id),
        id,
      ).toContain(id);
  });

  it('an added theme sets every token the dark theme sets', () => {
    const required = Object.keys(DARK).filter(name => !NOT_THEMED.test(name));
    for (const theme of THEMES) {
      if (theme.id === 'dark' || theme.id === 'light') continue;
      const own = tokensOf(blockSelector(theme))!;
      expect(
        required.filter(name => !(name in own)),
        `${theme.id} leaves these to its base`,
      ).toEqual([]);
    }
  });

  for (const theme of THEMES) {
    describe(theme.id, () => {
      const tokens = effectiveTokens(theme);
      const colour = (name: string) => {
        const value = tokens[name];
        if (value === undefined) throw new Error(`${name} is not defined`);
        return parseColour(resolveVar(tokens, value));
      };

      it('meets the contrast minimums', () => {
        const failures = pairs()
          .map(([fg, bg, min]) => ({ fg, bg, min, ratio: contrast(colour(fg), colour(bg)) }))
          .filter(p => p.ratio < p.min)
          .map(p => `${p.fg} on ${p.bg}: ${p.ratio.toFixed(2)} < ${p.min}`);
        expect(failures).toEqual([]);
      });

      it('gives each coloured status a distinct hue', () => {
        const close: string[] = [];
        for (const [i, a] of HUED_STATES.entries()) {
          for (const b of HUED_STATES.slice(i + 1)) {
            const [la, aa, ba] = oklab(colour(`--status-${a}`));
            const [lb, ab, bb] = oklab(colour(`--status-${b}`));
            const distance = Math.hypot(la - lb, aa - ab, ba - bb);
            if (distance < MIN_HUE_DISTANCE) close.push(`${a}/${b}: ${distance.toFixed(3)}`);
          }
        }
        expect(close).toEqual([]);
      });
    });
  }
});
