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
 *   >= 3:1 on the surfaces they separate, the popup edge never weaker than
 *   the control edge; the structural hairline of cards
 *   and panels (--border-default) 1.2-1.7:1, well under them;
 * - the accents that carry text (questions, the manager, the command line,
 *   the terminal, text on the brand fill) >= 4.5:1, the lanes >= 3:1;
 * - the command line's roles distinct colours, its string apart from the
 *   command name's status colours; the muted text a grey, not a link hue.
 *
 * It also holds each added theme to the whole token set: its block sets
 * every token the dark block sets, so no token leaks from the base theme.
 *
 * @vitest-environment node
 */

import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

import { THEMES, themeInfo, type ThemeInfo } from '@agent-harbor/webui-shared/lib/themes';

import { LARGE_SCREEN_THEME_SUBSTITUTES } from '~/lib/voice/calls/large-screen-theme';

const CSS = readFileSync(resolve(__dirname, '../app.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

type Tokens = Record<string, string>;

/**
 * The custom properties of every top-level rule whose selector list has
 * `selector` (a block is also keyed for a scoped preview: `:root,
 * :where([data-theme])`).
 */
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
        const selectors = head
          .replace(/"/g, "'")
          .split(',')
          .map(part => part.trim());
        if (selectors.includes(selector)) {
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

/** The inverse of `oklab`, clamped to sRGB. */
function fromOklab([l, a, b]: [number, number, number]): Rgb {
  const l3 = (l + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m3 = (l - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s3 = (l - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const linear = [
    4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3,
    -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3,
    -0.0041960863 * l3 - 0.7034186147 * m3 + 1.707614701 * s3,
  ];
  return linear.map(x => {
    const c = Math.min(1, Math.max(0, x));
    return Math.round(255 * (c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055));
  }) as Rgb;
}

/** An opaque colour, or `color-mix(in oklab, <a> N%, <b>)` of two. */
function parseMixedColour(value: string): Rgb {
  const m =
    /^color-mix\(in oklab,\s*(#\w+|rgb\([^)]*\))\s+([\d.]+)%,\s*(#\w+|rgb\([^)]*\))\)$/.exec(
      value.trim(),
    );
  if (!m) return parseColour(value);
  const p = Number(m[2]) / 100;
  const a = oklab(parseColour(m[1]!));
  const b = oklab(parseColour(m[3]!));
  return fromOklab([0, 1, 2].map(i => a[i]! * p + b[i]! * (1 - p)) as [number, number, number]);
}

const SURFACES = [
  '--surface-page',
  '--surface-section',
  '--surface-chrome',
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
  '--surface-chrome',
  '--surface-card',
  '--surface-popup',
  '--surface-hover',
];
/** The surfaces a control, a popup or a focus ring is drawn on or against. */
const BOUNDARY_SURFACES = [
  '--surface-page',
  '--surface-section',
  '--surface-chrome',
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
/** Shiki's token colours (app.css, `--syntax-token-*`), on the surfaces code is drawn on and the diff rows. */
const SYNTAX_TEXT = [
  '--syntax-foreground',
  '--syntax-token-keyword',
  '--syntax-token-string',
  '--syntax-token-constant',
  '--syntax-token-function',
  '--syntax-token-parameter',
  '--syntax-token-punctuation',
  '--syntax-token-comment',
];
const LANES = Array.from({ length: 12 }, (_, i) => `--lane-${i + 1}`);
/** The `:root` tokens that are layout, not colour: the same in every theme (the focus ring
 * width is one token for every theme; large-screen mode widens it, Design-System.md). */
const NOT_THEMED =
  /^--(card-|content-|center-column-|window-|motion-|focus-ring-|touch-target|safe-area-inset-)/;
/** Derived tokens, one rule for every theme: the syntax colours are the command line's. */
const DERIVED = /^--syntax-/;

/**
 * The minimum OKLab distance (Euclidean, L in 0-1) between two status
 * colours, and between the brand and a status colour: about where two small
 * marks (a 6 px dot, a chip's word) still read as different colours side by
 * side. Fjord's old running/paused (0.026) and Nocturne's brand/queued (0)
 * did not.
 */
const MIN_HUE_DISTANCE = 0.08;
/**
 * Success and waiting sit next to each other on a yellow-green axis that
 * colour-vision deficiencies shorten further: Solar Dark's old olive pair
 * (0.083) passed 0.08 and still read as one colour.
 */
const MIN_SUCCESS_WAITING_DISTANCE = 0.1;
/**
 * The brand (a selected row's marker, Go, Approve, links) and a status dot
 * beside it: Solar Light's and Onyx's old running (0.090, 0.093) passed 0.08
 * and still read as one blue family with the brand.
 */
const MIN_BRAND_STATUS_DISTANCE = 0.1;
/**
 * The status colours compared pairwise: the six hues and the two greys
 * (neutral is skipped's). The two greys are not held apart from each other:
 * their words and glyphs tell paused from skipped.
 */
const DISTINCT_STATES = [...HUED_STATES, 'paused', 'skipped'];
const GREYS = ['paused', 'skipped'];

/**
 * The luminance ratio between a divider (--border-default) and the hovered
 * or selected row it crosses: Fjord's old divider was the hover fill itself
 * (1:1), so a hovered row lost its rules.
 */
const MIN_DIVIDER_ON_HOVER = 1.1;

/**
 * The segmented control (app.css `.segmented`) reads as a switch in every
 * theme with one edge: its edgeless track (a tint of the primary text over
 * the surface it sits on) stands off each of those surfaces (light's old
 * --surface-inset track was 1.06-1.10:1 against the white surface), and the
 * selected segment's hairline stands off the track as a UI boundary
 * (its old edgeless fill was 1.31:1).
 */
const MIN_SEGMENTED_TRACK = 1.2;
const SEGMENTED_SURFACES = [
  '--surface-page',
  '--surface-section',
  '--surface-card',
  '--surface-elevated',
  '--surface-popup',
  '--surface-input',
];
/** A declaration of the first rule whose selector starts with `head` (nested rules too). */
function declarationOf(head: RegExp, property: string): string {
  const m = new RegExp(`${head.source}[^{]*\\{([^}]*)\\}`).exec(CSS);
  if (!m) throw new Error(`no rule ${head.source}`);
  const d = new RegExp(`(?:^|;)\\s*${property}\\s*:\\s*([^;]+)`).exec(m[1]!);
  if (!d) throw new Error(`${head.source} has no ${property}`);
  return d[1]!.trim();
}
const SEGMENTED_TRACK = declarationOf(/\.segmented\s*(?=\{)/, 'background-color');
const SEGMENTED_SELECTED_EDGE = /inset 0 0 0 1px (var\(--[\w-]+\))/.exec(
  declarationOf(/\.segmented-item:is\(\s*\[aria-pressed='true'\]/, 'box-shadow'),
)![1]!;

/**
 * The structural hairline (--border-default, `border-bdr`): the edge of a card,
 * a panel, a table and a section rule, on the fills they sit on (the section)
 * and carry (the elevated card). Visible (>= 1.2:1; Light's old #e2e8f0 was
 * 1.18:1 on a card) and well under the control edge's 3:1, so a container
 * never reads as a control and nested frames do not draw strong double lines
 * (the operator, 2026-11-24: "too heavy on high-contrast borders").
 */
const STRUCTURE_BAND: [min: number, max: number] = [1.2, 1.7];
const STRUCTURE_SURFACES = ['--surface-section', '--surface-elevated'];

/**
 * How far a diff row's tint moves the section's colour (OKLab a/b, the hue
 * plane): Fjord's old added rows (13 % of its pale green, 0.014; then 22 %,
 * 0.023) read as plain grey and as a neutral highlight.
 */
const MIN_DIFF_TINT = 0.025;

/**
 * The command line's argument roles (Shiki's keyword, string, constant,
 * function and parameter colours too): each its own colour.
 */
const CMD_ARGS = [
  '--cmd-flag',
  '--cmd-string',
  '--cmd-path',
  '--cmd-op',
  '--cmd-var',
  '--cmd-redir',
];
const MIN_CMD_ROLE_DISTANCE = 0.06;
/**
 * The command name takes its stage's status colour (CommandLine.tsx); its
 * string argument sits right after it, so the two differ by a status's
 * distance: Onyx's string and succeeded name were both #98c379.
 */
const CMD_NAMES = ['--cmd-ok', '--cmd-fail', '--cmd-running'];

/**
 * The muted text (timestamps, metadata) is a grey: OKLab chroma at most this.
 * Nocturne's old periwinkle (0.065) read as link text.
 */
const MAX_MUTED_CHROMA = 0.06;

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
  all(['--action-primary-text'], ['--action-primary', '--action-primary-hover'], 4.5);
  // The bell's count pill (InputRequiredIndicator): its numeral on the amber
  // fill, and the bell glyph itself (an icon: 3:1) on the bars.
  all(['--text-on-waiting'], ['--status-waiting-fill'], 4.5);
  all(['--status-waiting'], ['--surface-chrome', '--surface-page'], 3);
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
  // A control inside a hovered or selected row (a list's input, a row's button).
  all(['--border-interactive'], ['--surface-hover'], 3);
  all(['--question-fg'], ['--surface-page', '--surface-section', '--surface-card'], 4.5);
  all(['--question-edge'], ['--surface-page', '--surface-section'], 3);
  all(['--manager-accent'], ['--surface-section', '--surface-popup'], 4.5);
  all(CMD_TEXT, ['--surface-page', '--surface-section', '--surface-card'], 4.5);
  all(
    SYNTAX_TEXT,
    [
      '--surface-page',
      '--surface-section',
      '--surface-card',
      '--surface-elevated',
      '--surface-popup',
    ],
    4.5,
  );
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
    const keyed = [...CSS.matchAll(/:root\[data-theme=['"]([\w-]+)['"]\]\s*[,{]/g)].map(m => m[1]);
    for (const id of keyed)
      expect(
        THEMES.map(t => t.id),
        id,
      ).toContain(id);
  });

  it('every block also applies to a scoped element (the theme picker previews)', () => {
    // The dark base and its syntax colours (not the layout-only `:root` blocks).
    const scopedDark = tokensOf(':where([data-theme])')!;
    expect(DARK).toMatchObject(scopedDark);
    expect(scopedDark).toHaveProperty('--surface-page');
    expect(scopedDark).toHaveProperty('--syntax-token-keyword');
    expect(tokensOf(':where([data-theme].light)')).toEqual(LIGHT);
    for (const theme of THEMES) {
      if (theme.id === 'dark' || theme.id === 'light') continue;
      expect(tokensOf(`[data-theme='${theme.id}']`), theme.id).toEqual(
        tokensOf(blockSelector(theme)),
      );
    }
  });

  it('an added theme sets every token the dark theme sets', () => {
    const required = Object.keys(DARK).filter(
      name => !NOT_THEMED.test(name) && !DERIVED.test(name),
    );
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
        return parseMixedColour(resolveVar(tokens, value));
      };

      it('meets the contrast minimums', () => {
        const failures = pairs()
          .map(([fg, bg, min]) => ({ fg, bg, min, ratio: contrast(colour(fg), colour(bg)) }))
          .filter(p => p.ratio < p.min)
          .map(p => `${p.fg} on ${p.bg}: ${p.ratio.toFixed(2)} < ${p.min}`);
        expect(failures).toEqual([]);
      });

      const distance = (x: string, y: string) => {
        const [la, aa, ba] = oklab(colour(x));
        const [lb, ab, bb] = oklab(colour(y));
        return Math.hypot(la - lb, aa - ab, ba - bb);
      };

      it('gives each status a colour of its own, apart from the brand', () => {
        const close: string[] = [];
        const check = (x: string, y: string, min = MIN_HUE_DISTANCE) => {
          const d = distance(x, y);
          if (d < min) close.push(`${x}/${y}: ${d.toFixed(3)} < ${min}`);
        };
        for (const [i, a] of DISTINCT_STATES.entries()) {
          for (const b of DISTINCT_STATES.slice(i + 1)) {
            if (GREYS.includes(a) && GREYS.includes(b)) continue;
            check(`--status-${a}`, `--status-${b}`);
          }
          check('--brand-primary', `--status-${a}`, MIN_BRAND_STATUS_DISTANCE);
        }
        check('--status-success', '--status-waiting', MIN_SUCCESS_WAITING_DISTANCE);
        expect(close).toEqual([]);
      });

      it("gives the command line's roles colours of their own", () => {
        const close: string[] = [];
        const check = (x: string, y: string, min: number) => {
          const d = distance(x, y);
          if (d < min) close.push(`${x}/${y}: ${d.toFixed(3)} < ${min}`);
        };
        for (const [i, a] of CMD_ARGS.entries())
          for (const b of CMD_ARGS.slice(i + 1)) check(a, b, MIN_CMD_ROLE_DISTANCE);
        for (const name of CMD_NAMES) check('--cmd-string', name, MIN_HUE_DISTANCE);
        expect(close).toEqual([]);
      });

      it('keeps the muted text a grey', () => {
        const [, a, b] = oklab(colour('--text-muted'));
        expect(Math.hypot(a, b), '--text-muted chroma').toBeLessThanOrEqual(MAX_MUTED_CHROMA);
      });

      /** A diff row's tint (`color-mix(in …, <colour> N%, transparent)`) over the section. */
      const diffRow = (name: string): Rgb => {
        const value = resolveVar(tokens, tokens[name]!);
        const m = /^color-mix\(in \w+,\s*(.+?)\s+([\d.]+)%,\s*transparent\)$/.exec(value);
        if (!m) throw new Error(`${name} is not a tint: ${value}`);
        const tint = parseColour(m[1]!);
        const alpha = Number(m[2]) / 100;
        const under = colour('--surface-section');
        return tint.map((c, i) => Math.round(c * alpha + under[i]! * (1 - alpha))) as Rgb;
      };

      it('keeps code legible on the diff rows, and their tints visible', () => {
        const failures: string[] = [];
        for (const row of ['--diff-add-bg', '--diff-del-bg']) {
          const bg = diffRow(row);
          for (const fg of [...SYNTAX_TEXT, '--text-primary', '--text-secondary']) {
            const ratio = contrast(colour(fg), bg);
            if (ratio < 4.5) failures.push(`${fg} on ${row}: ${ratio.toFixed(2)}`);
          }
          const [, a1, b1] = oklab(bg);
          const [, a2, b2] = oklab(colour('--surface-section'));
          const tint = Math.hypot(a1 - a2, b1 - b2);
          if (tint < MIN_DIFF_TINT)
            failures.push(`${row} tint ${tint.toFixed(3)} < ${MIN_DIFF_TINT}`);
        }
        expect(failures).toEqual([]);
      });

      it('draws cards and panels with a hairline, not the control edge', () => {
        const [min, max] = STRUCTURE_BAND;
        const outside = STRUCTURE_SURFACES.map(bg => ({
          bg,
          ratio: contrast(colour('--border-default'), colour(bg)),
        }))
          .filter(p => p.ratio < min || p.ratio > max)
          .map(p => `--border-default on ${p.bg}: ${p.ratio.toFixed(2)} not in ${min}-${max}`);
        expect(outside).toEqual([]);
      });

      it('draws the popup edge at least as strong as the control edge', () => {
        // A popup is drawn over controls: its edge must not read weaker than
        // the inputs around it (Design-System.md "Borders", point 3).
        const weaker = BOUNDARY_SURFACES.map(bg => ({
          bg,
          popup: contrast(colour('--border-popup'), colour(bg)),
          control: contrast(colour('--border-interactive'), colour(bg)),
        }))
          .filter(p => p.popup < p.control)
          .map(
            p =>
              `--border-popup on ${p.bg}: ${p.popup.toFixed(2)} < control ${p.control.toFixed(2)}`,
          );
        expect(weaker).toEqual([]);
      });

      it('draws the segmented control as a switch: a visible track, an edged selection', () => {
        const m = /^color-mix\(in srgb,\s*(.+?)\s+([\d.]+)%,\s*transparent\)$/.exec(
          resolveVar(tokens, SEGMENTED_TRACK),
        );
        if (!m) throw new Error(`.segmented track is not a tint: ${SEGMENTED_TRACK}`);
        const tint = parseColour(m[1]!);
        const alpha = Number(m[2]) / 100;
        const edge = parseColour(resolveVar(tokens, SEGMENTED_SELECTED_EDGE));
        const failures: string[] = [];
        for (const surface of SEGMENTED_SURFACES) {
          const under = colour(surface);
          const track = tint.map((c, i) => Math.round(c * alpha + under[i]! * (1 - alpha))) as Rgb;
          const off = contrast(track, under);
          if (off < MIN_SEGMENTED_TRACK)
            failures.push(`track on ${surface}: ${off.toFixed(2)} < ${MIN_SEGMENTED_TRACK}`);
          const selected = contrast(edge, track);
          if (selected < 3)
            failures.push(`selected edge on the track over ${surface}: ${selected.toFixed(2)} < 3`);
        }
        expect(failures).toEqual([]);
      });

      it('keeps a row divider visible on a hovered row', () => {
        const ratio = contrast(colour('--border-default'), colour('--surface-hover'));
        expect(ratio, '--border-default on --surface-hover').toBeGreaterThanOrEqual(
          MIN_DIVIDER_ON_HOVER,
        );
      });
    });
  }
});

/**
 * The rows after a pending fork point are dimmed (activity-feed.md FEED-40):
 * their text stays at least 3:1 on the page in every theme. The dimmed rule's
 * `opacity` (1 when it sets none) is blended over the page with each text
 * token, or with the rule's own `color` when it sets one.
 *
 * The rule's colour holds only when all of the row's text draws in it: a rule
 * over everything in the row (and in a production card drawn as a row) sets
 * `--text-muted` over every other colour rule, an `opacity` lands only on the
 * graphics (marks, avatars, dots), and the fills and guides the feed mixes
 * from its text colour fade to 45 % instead.
 */
describe('dimmed fork rows (FEED-40)', () => {
  const FEED_CSS = readFileSync(
    resolve(__dirname, '../../../shared/src/components/activity-feed/activity-feed.css'),
    'utf8',
  ).replace(/\/\*[\s\S]*?\*\//g, '');
  const rule = /\.af\[data-dimmed\]\s*\{([^}]*)\}/.exec(FEED_CSS);
  const declared = (property: string) =>
    rule
      ? new RegExp(`(?:^|;)\\s*${property}\\s*:\\s*([^;]+)`).exec(rule[1]!)?.[1]?.trim()
      : undefined;

  it('has a dimmed rule', () => {
    expect(rule).not.toBeNull();
  });

  it('keeps every text token at 3:1 on the page in every theme', () => {
    const opacity = Number(declared('opacity') ?? '1');
    const ownColour = declared('color');
    const failures: string[] = [];
    for (const theme of THEMES) {
      const tokens = effectiveTokens(theme);
      const page = parseMixedColour(resolveVar(tokens, tokens['--surface-page']!));
      const texts = ownColour ? [ownColour] : TEXT.map(name => `var(${name})`);
      for (const text of texts) {
        const fg = parseMixedColour(resolveVar(tokens, text));
        const shown = fg.map((c, i) => c * opacity + page[i]! * (1 - opacity)) as Rgb;
        const ratio = contrast(shown, page);
        if (ratio < 3) failures.push(`${theme.id} ${text}: ${ratio.toFixed(2)} < 3`);
      }
    }
    expect(failures).toEqual([]);
  });

  /** The feed's style sheets, in the order app.css imports them (the cascade's), comments stripped. */
  const FEED_DIR = resolve(__dirname, '../../../shared/src/components/activity-feed');
  const FEED_SHEETS = [
    ...CSS.matchAll(/@import\s+'[^']*\/components\/activity-feed\/([\w-]+\.css)'/g),
  ].map(m => m[1]!);
  const ALL_FEED_CSS = FEED_SHEETS.map(name => readFileSync(resolve(FEED_DIR, name), 'utf8'))
    .join('\n')
    .replace(/\/\*[\s\S]*?\*\//g, '');

  /** A selector list split at its top-level commas (not those inside `:not(…)`). */
  const selectorsOf = (list: string): string[] => {
    const out: string[] = [];
    let depth = 0;
    let start = 0;
    for (let i = 0; i < list.length; i++) {
      if (list[i] === '(') depth += 1;
      else if (list[i] === ')') depth -= 1;
      else if (list[i] === ',' && depth === 0) {
        out.push(list.slice(start, i).trim());
        start = i + 1;
      }
    }
    out.push(list.slice(start).trim());
    return out.map(selector =>
      selector.replace(/\s+/g, ' ').replace(/\( /g, '(').replace(/ \)/g, ')'),
    );
  };

  /** Every innermost rule of the feed's sheets, as [selectors, body], in cascade order. */
  const feedRules = [...ALL_FEED_CSS.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map(
    m => [selectorsOf(m[1]!), m[2]!] as const,
  );
  /** A declaration's value, its whitespace collapsed (a mix wrapped over lines reads as one). */
  const valueOf = (body: string, property: string) =>
    new RegExp(`(?:^|;)\\s*${property}\\s*:\\s*([^;]+)`)
      .exec(body)?.[1]
      ?.replace(/\s+/g, ' ')
      .replace(/\( /g, '(')
      .replace(/ \)/g, ')')
      .trim();
  const DIMMED = /\[data-dimmed\]/;
  const rulesFor = (selector: string) =>
    feedRules.filter(([selectors]) => selectors.includes(selector)).map(([, body]) => body);

  it("draws all of a dimmed row's text in --text-muted, over every other colour rule", () => {
    const muted = feedRules
      .filter(([, body]) => valueOf(body, 'color') === 'var(--text-muted) !important')
      .flatMap(([selectors]) => selectors);
    // Everything in the row but its marks and avatars, which fade instead, its
    // pseudo-elements' glyphs too; a production card drawn as a row, and
    // everything in it but its avatar, pseudo-elements too.
    const row = '.af[data-dimmed] :not(.af-mark, .af-mark *, [data-avatar], [data-avatar] *)';
    const card = '[data-card-type][data-dimmed] :not([data-avatar], [data-avatar] *)';
    expect(muted).toEqual(
      expect.arrayContaining([
        row,
        `${row}::after`,
        `${row}::before`,
        '[data-card-type][data-dimmed]',
        card,
        `${card}::before`,
        `${card}::after`,
      ]),
    );
    // Every pseudo-element that draws a glyph (`content` with text) sits on an
    // element the muted `::before`/`::after` rules reach: one inside the row,
    // neither the row itself (the rules match descendants) nor a mark or an
    // avatar (which they skip).
    const glyphs = feedRules
      .filter(([, body]) => /(?:^|;)\s*content\s*:\s*'[^']+'/.test(body))
      .flatMap(([selectors]) => selectors)
      .filter(selector => /::?(before|after)$/.test(selector));
    expect(glyphs.length).toBeGreaterThan(0);
    for (const glyph of glyphs) {
      const element = glyph.replace(/::?(before|after)$/, '');
      const subject = element.split(/\s*[\s>+~]\s*/).pop() ?? '';
      expect(subject, `${glyph} is drawn on the row itself`).not.toMatch(/^\.af(?![\w-])/);
      expect(element, `${glyph} is drawn in a mark or an avatar`).not.toMatch(
        /\.af-mark(?![\w-])|\[data-avatar\]/,
      );
    }
    // The question badge's disc, dimmed, is an outline in its faded edge: no
    // filled disc under a "?" that the muted rule recolours.
    const badge = rulesFor('.af[data-dimmed] .af-question-label::before');
    expect(badge.some(body => valueOf(body, 'background') === 'transparent')).toBe(true);
    expect(badge.some(body => /var\(--question-edge\)/.test(valueOf(body, 'border') ?? ''))).toBe(
      true,
    );
  });

  it('fades only the graphics of a dimmed row or card, and its fills, edges and guides to 45 %', () => {
    // Every `opacity` under a dimmed selector lands on a mark, an avatar or a dot.
    const faded = feedRules.filter(
      ([selectors, body]) =>
        selectors.some(selector => DIMMED.test(selector)) && valueOf(body, 'opacity') !== undefined,
    );
    expect(faded.length).toBeGreaterThan(0);
    for (const [selectors, body] of faded) {
      expect(valueOf(body, 'opacity')).toBe('0.45');
      for (const selector of selectors) {
        expect(selector).toMatch(
          /(?::is\(\.af-mark, \[data-avatar\], \.af-dot\)|\[data-avatar\])$/,
        );
      }
    }

    // The feed's tokens, the last declaration winning as in the cascade.
    const feedTokens = new Map<string, string>();
    for (const [selectors, body] of feedRules) {
      if (!selectors.some(selector => /^(\[data-activity-feed\]|\.af-feed)$/.test(selector))) {
        continue;
      }
      for (const m of body.matchAll(/(--[\w-]+)\s*:\s*([^;]+)/g)) {
        feedTokens.set(m[1]!, m[2]!.replace(/\s+/g, ' ').trim());
      }
    }
    /** A token's value through its chain of plain aliases (`var(--x)`). */
    const resolved = (name: string): string => {
      let value = feedTokens.get(name) ?? '';
      for (let hops = 0; hops < 8; hops++) {
        const next = /^var\((--[\w-]+)\)$/.exec(value)?.[1];
        if (!next || !feedTokens.has(next)) break;
        value = feedTokens.get(next)!;
      }
      return value;
    };
    const mixedFromText = [...feedTokens.keys()].filter(name =>
      /^color-mix\(.*var\(--text-[\w-]+\).*transparent\)$/.test(resolved(name)),
    );
    // The Tailwind colour aliases the cards and the feed's components fill or
    // edge with (`bg-*`, `border-*`), but the opaque surfaces.
    const THEME = /@theme \{([\s\S]*?)\n\}/.exec(CSS)![1]!;
    const themeAliases = new Map(
      [...THEME.matchAll(/--color-([\w-]+):\s*([^;]+);/g)].map(m => [m[1]!, m[2]!.trim()]),
    );
    const SHARED = resolve(__dirname, '../../../shared/src/components');
    const roots = [
      'task-details/ActivityCard.tsx',
      'task-details/HarnessActivityCards.tsx',
      ...readdirSync(resolve(SHARED, 'task-details/cards'))
        .filter(name => name.endsWith('.tsx'))
        .map(name => `task-details/cards/${name}`),
      ...readdirSync(resolve(SHARED, 'activity-feed'))
        .filter(name => name.endsWith('.tsx'))
        .map(name => `activity-feed/${name}`),
    ].map(path => resolve(SHARED, path));
    // With the component modules they import (a class map such as
    // status-tone.ts, a child such as CitationChips.tsx), one level deep, but
    // those rendered in a Portal, outside the row (the output inspector).
    const PORTALLED = [resolve(SHARED, 'task-details/OutputInspectionModal.tsx')];
    const files = new Set(roots);
    for (const root of roots) {
      for (const m of readFileSync(root, 'utf8').matchAll(/from '(\.\.?\/[^']+)'/g)) {
        const base = resolve(dirname(root), m[1]!.replace(/\.js$/, ''));
        const found = ['.tsx', '.ts'].map(ext => base + ext).find(path => existsSync(path));
        if (found && found.startsWith(SHARED) && !PORTALLED.includes(found)) files.add(found);
      }
    }
    const sources = [...files].map(path => readFileSync(path, 'utf8'));
    // A fill or an edge: `bg-*`, `border-*` and its sides (`border-l-*`).
    const FILL = /(?<![\w-])(?:bg|border(?:-(?:x|y|t|r|b|l))?)-/.source;
    const fillAliases = new Set<string>();
    const arbitraryVars = new Set<string>();
    for (const source of sources) {
      for (const m of source.matchAll(new RegExp(`${FILL}([a-z][a-z0-9-]*)`, 'g'))) {
        const value = themeAliases.get(m[1]!);
        if (value && !/^var\(--surface-(page|inset|overlay|active|section)\)$/.test(value)) {
          fillAliases.add(`--color-${m[1]!}`);
        }
      }
      for (const m of source.matchAll(new RegExp(`${FILL}\\[var\\((--[\\w-]+)\\)\\]`, 'g'))) {
        if (!/^--surface-(page|inset|overlay)$/.test(m[1]!)) arbitraryVars.add(m[1]!);
      }
    }
    expect(mixedFromText.length).toBeGreaterThan(0);
    expect(fillAliases.size).toBeGreaterThan(0);

    const children = rulesFor(':is(.af[data-dimmed], [data-card-type][data-dimmed]) > *')[0];
    const outermost = rulesFor(
      ':is(.af[data-dimmed], [data-card-type][data-dimmed]):not(:is(.af[data-dimmed], [data-card-type][data-dimmed]) *)',
    )[0];
    expect(children, "a rule for a dimmed row's or card's children").toBeDefined();
    expect(outermost, 'a rule for the outermost dimmed row or card').toBeDefined();
    for (const name of [...mixedFromText, ...fillAliases, ...arbitraryVars]) {
      const dim = /^var\((--af-dim-[\w-]+)\)$/.exec(valueOf(children!, name) ?? '')?.[1];
      expect(dim, `${name} in a dimmed row's children`).toBeDefined();
      // Any colour space: 45 % of the token as the row inherits it, mixed with transparent.
      expect(valueOf(outermost!, dim!), `${dim}`).toMatch(
        new RegExp(`^color-mix\\(in [a-z]+, var\\(${name}\\) 45%, transparent\\)$`),
      );
    }
  });
});

/**
 * Large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9) draws text only in
 * `--text-primary` on `--surface-page`, at 7:1 (WCAG 2.2, 1.4.6). A theme
 * whose pair is below that is shown in this mode as its base theme, listed in
 * LARGE_SCREEN_THEME_SUBSTITUTES; a theme that meets it is never substituted.
 * The buttons' edges (`--brand-primary`, `--status-success`) are held to 3:1
 * on the page by `pairs()` above.
 */
describe('large-screen mode (WCALL-AREQ9)', () => {
  const pagePair = (theme: ThemeInfo) => {
    const tokens = effectiveTokens(theme);
    return contrast(
      parseMixedColour(resolveVar(tokens, tokens['--text-primary']!)),
      parseMixedColour(resolveVar(tokens, tokens['--surface-page']!)),
    );
  };

  it("each theme's primary text is 7:1 on the page, or the theme is substituted by its base", () => {
    const failures: string[] = [];
    for (const theme of THEMES) {
      const ratio = pagePair(theme);
      const substitute = LARGE_SCREEN_THEME_SUBSTITUTES[theme.id];
      if (ratio >= 7) {
        if (substitute !== undefined) failures.push(`${theme.id} is 7:1 yet substituted`);
        continue;
      }
      if (substitute !== theme.base)
        failures.push(`${theme.id}: ${ratio.toFixed(2)}:1, substitute ${substitute ?? 'none'}`);
      else if (pagePair(themeInfo(substitute)) < 7)
        failures.push(`${theme.id}'s substitute ${substitute} is under 7:1`);
    }
    expect(failures).toEqual([]);
  });
});
