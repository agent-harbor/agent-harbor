// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `ah-tui-kit`: the Extension Page Kit's TUI side
 * (specs/Design-System/UI-Kit.md § "`ah-tui-kit`: the TUI side").
 *
 * A plugin's `renderTui` still returns an ANSI frame (the frame protocol is
 * unchanged, specs/Plugin-Framework.md § The Frame Protocol). This module is the
 * vocabulary it builds that frame from, so that every extension's TUI rendering
 * speaks the web kit's tones and follows the TUI's theme:
 *
 * - **Tones** are the web kit's nine states plus `text`, `muted`, `heading` and
 *   `accent`. Each is written as one of the 16-colour SGR foreground indices of
 *   the `terminal` theme's role mapping (specs/TUI-Color-Theme.md TCT-AREQ2) and
 *   the bold, dim and reverse attributes, never a colour of the plugin's
 *   choosing. The TUI's compositor maps those indices back to its theme's roles
 *   (palette parity), so a `success` cell is drawn in the theme's success
 *   colour, and drops the colour at `color_depth = "none"`.
 * - **Helpers** lay text out by display width: {@link seg}, {@link line},
 *   {@link columns}, {@link stackedBar} and {@link kpis}. Every text is stripped of
 *   control characters before it is placed, so a name taken from data cannot
 *   inject an escape sequence; no line is ever wider than the width it is
 *   given; and each styled segment ends with a reset, so no style leaks.
 * - **Glyphs**: a `unicode` and an `ascii` set (TCT-AREQ4's `glyphs` rung). The
 *   TUI names the one it draws with in the `theme` contribution event
 *   (`value: { base, depth, glyphs }`); {@link themeFromEvent} reads it.
 *
 * Pure and dependency-free: it runs in the plugin's worker, never in the TUI.
 *
 * SGR reference: ECMA-48 § 8.3.117, https://en.wikipedia.org/wiki/ANSI_escape_code#SGR
 */

/** The web kit's tone states (UI-Kit.md § Tones), in its order. */
export const TUI_TONE_STATES = [
  'active',
  'queued',
  'waiting',
  'warning',
  'error',
  'success',
  'paused',
  'skipped',
  'neutral',
] as const;

/** Every tone a segment may take: the nine states and the four text roles. */
export const TUI_TONES = [...TUI_TONE_STATES, 'text', 'muted', 'heading', 'accent'] as const;

export type TuiTone = (typeof TUI_TONES)[number];

/**
 * Each tone as SGR parameters. Colours are TCT-AREQ2's role indices only:
 * 31 error (red), 32 success and accent (green), 33 warning (yellow), 34
 * primary (blue); muted text is the default foreground with dim (2), which is
 * how TCT-AREQ2 draws `muted`. A state the TUI has no colour role for takes the
 * nearest role and an attribute: `waiting` is the warning colour in bold (it
 * asks for the reader), `queued`, `paused` and `skipped` are muted. `text` and
 * `neutral` are the default foreground (no SGR), `heading` is bold.
 */
export const TONE_SGR: Readonly<Record<TuiTone, string>> = Object.freeze({
  active: '34',
  queued: '2',
  waiting: '33;1',
  warning: '33',
  error: '31',
  success: '32',
  paused: '2',
  skipped: '2',
  neutral: '',
  text: '',
  muted: '2',
  heading: '1',
  accent: '32',
});

/**
 * Every SGR parameter this module ever writes: the reset, bold, dim, reverse
 * and the four colour indices of {@link TONE_SGR}. A test holds the output to
 * this set.
 */
export const EMITTED_SGR_PARAMS: readonly number[] = Object.freeze([0, 1, 2, 7, 31, 32, 33, 34]);

/** A run of text with one style. Build it with {@link seg}. */
export interface Segment {
  text: string;
  tone?: TuiTone;
  bold?: boolean;
  dim?: boolean;
  reverse?: boolean;
}

/** Attributes a segment may add to its tone. */
export interface SegmentAttrs {
  bold?: boolean;
  dim?: boolean;
  reverse?: boolean;
}

/** A glyph set (TCT-AREQ4): every glyph the helpers draw. */
export interface GlyphSet {
  name: 'unicode' | 'ascii';
  /** Marks a cut at the end of a line. */
  ellipsis: string;
  /** Between the items of a strip or a title's meta. */
  separator: string;
  /** A status dot. */
  dot: string;
  /** The fills of a stacked bar's parts, in turn, so parts differ by shape too. */
  barFills: readonly string[];
  /** Rising and falling trends. */
  up: string;
  down: string;
  /** Done and failed marks. */
  check: string;
  cross: string;
}

/** The Unicode glyph set, the default. */
export const UNICODE_GLYPHS: GlyphSet = Object.freeze({
  name: 'unicode',
  ellipsis: '…',
  separator: '·',
  dot: '●',
  barFills: Object.freeze(['█', '▓', '▒', '░']),
  up: '▲',
  down: '▼',
  check: '✓',
  cross: '✗',
});

/** The ASCII glyph set: nothing non-ASCII is written (TCT-AREQ4 `ascii`). */
export const ASCII_GLYPHS: GlyphSet = Object.freeze({
  name: 'ascii',
  ellipsis: '~',
  separator: '|',
  dot: '*',
  barFills: Object.freeze(['#', '=', '+', '-']),
  up: '^',
  down: 'v',
  check: '+',
  cross: 'x',
});

/** The glyph set a name selects; anything but `ascii` is Unicode. */
export function glyphSet(name: unknown): GlyphSet {
  return name === 'ascii' ? ASCII_GLYPHS : UNICODE_GLYPHS;
}

/** What the TUI's `theme` contribution event tells a plugin. */
export interface TuiTheme {
  base: 'dark' | 'light';
  depth: 'truecolor' | '256' | '16' | 'none';
  glyphs: GlyphSet;
}

const DEPTHS = ['truecolor', '256', '16', 'none'] as const;

/**
 * Reads the `value` of a `theme` contribution event (`{ base, depth, glyphs }`,
 * UI-Kit.md § Palette parity). Anything missing or unknown takes the default:
 * dark, true colour, Unicode, so a plugin that never got the event renders as
 * before.
 */
export function themeFromEvent(value: unknown): TuiTheme {
  const v = value && typeof value === 'object' ? (value as Record<string, unknown>) : {};
  // Bracket access: the WebUI's stricter tsconfig (noPropertyAccessFromIndexSignature)
  // checks this module too, through the first-party plugins its stories render.
  const depth = DEPTHS.find(d => d === v['depth']) ?? 'truecolor';
  return {
    base: v['base'] === 'light' ? 'light' : 'dark',
    depth,
    glyphs: glyphSet(v['glyphs']),
  };
}

const ESC = '\u001b';
const RESET = `${ESC}[0m`;

/**
 * Control characters and invisible format characters that can reorder or hide
 * text: C0 and C1 controls with DEL (`\p{Cc}`), the bidirectional embeddings,
 * overrides and isolates, and the line and paragraph separators.
 */
const CONTROLS = /[\p{Cc}\u2028\u2029\u202a-\u202e\u2066-\u2069]/gu;

/** `s` as text with every control character removed (ESC included). */
export function stripControls(s: unknown): string {
  return String(s ?? '').replace(CONTROLS, '');
}

// ---------------------------------------------------------------- width --

const segmenter =
  typeof Intl !== 'undefined' && 'Segmenter' in Intl
    ? new Intl.Segmenter(undefined, { granularity: 'grapheme' })
    : null;

/** The grapheme clusters of `s` (code points when the runtime has no segmenter). */
function graphemes(s: string): string[] {
  if (!segmenter) return [...s];
  return Array.from(segmenter.segment(s), part => part.segment);
}

const ZERO_WIDTH = /^(?:[\p{Mn}\p{Me}\p{Cf}]|[\u200b-\u200d]|[\ufe00-\ufe0f])+$/u;
const PICTOGRAPHIC = /\p{Extended_Pictographic}/u;

/**
 * Whether a code point is East Asian Wide or Fullwidth (Unicode Standard Annex
 * #11, https://www.unicode.org/reports/tr11/): the ranges terminals draw over
 * two cells.
 */
function isWide(cp: number): boolean {
  return (
    (cp >= 0x1100 && cp <= 0x115f) ||
    (cp >= 0x231a && cp <= 0x231b) ||
    (cp >= 0x2329 && cp <= 0x232a) ||
    (cp >= 0x2e80 && cp <= 0x303e) ||
    (cp >= 0x3041 && cp <= 0x33ff) ||
    (cp >= 0x3400 && cp <= 0x4dbf) ||
    (cp >= 0x4e00 && cp <= 0x9fff) ||
    (cp >= 0xa000 && cp <= 0xa4cf) ||
    (cp >= 0xa960 && cp <= 0xa97f) ||
    (cp >= 0xac00 && cp <= 0xd7a3) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xfe10 && cp <= 0xfe19) ||
    (cp >= 0xfe30 && cp <= 0xfe6f) ||
    (cp >= 0xff00 && cp <= 0xff60) ||
    (cp >= 0xffe0 && cp <= 0xffe6) ||
    (cp >= 0x1f300 && cp <= 0x1f64f) ||
    (cp >= 0x1f900 && cp <= 0x1f9ff) ||
    (cp >= 0x20000 && cp <= 0x3fffd)
  );
}

/** The cells one grapheme cluster takes: 0, 1 or 2. */
function clusterWidth(cluster: string): number {
  if (ZERO_WIDTH.test(cluster)) return 0;
  const first = cluster.codePointAt(0) ?? 0;
  if (isWide(first)) return 2;
  // An emoji presentation (VS16) or a pictograph joined into a sequence.
  if (cluster.includes('\ufe0f') && PICTOGRAPHIC.test(cluster)) return 2;
  if (cluster.length > 2 && PICTOGRAPHIC.test(cluster) && cluster.includes('\u200d')) return 2;
  return 1;
}

/** The display width of text in terminal cells (control characters count 0). */
export function displayWidth(text: string): number {
  let width = 0;
  for (const cluster of graphemes(stripControls(text))) width += clusterWidth(cluster);
  return width;
}

/**
 * `text` cut to at most `width` cells, ending in the glyph set's ellipsis when
 * it was cut. Never splits a grapheme cluster or a wide character.
 */
export function truncate(text: string, width: number, glyphs: GlyphSet = UNICODE_GLYPHS): string {
  const clean = stripControls(text);
  const room = Math.max(0, Math.floor(width));
  if (displayWidth(clean) <= room) return clean;
  const mark = displayWidth(glyphs.ellipsis) <= room ? glyphs.ellipsis : '';
  const budget = room - displayWidth(mark);
  let out = '';
  let used = 0;
  for (const cluster of graphemes(clean)) {
    const w = clusterWidth(cluster);
    if (used + w > budget) break;
    out += cluster;
    used += w;
  }
  return out + mark;
}

// ------------------------------------------------------------- segments --

/** A segment: `text` (stripped when placed) in `tone`, with optional attributes. */
export function seg(text: unknown, tone?: TuiTone, attrs: SegmentAttrs = {}): Segment {
  const out: Segment = { text: stripControls(text) };
  if (tone !== undefined && (TUI_TONES as readonly string[]).includes(tone)) out.tone = tone;
  if (attrs.bold) out.bold = true;
  if (attrs.dim) out.dim = true;
  if (attrs.reverse) out.reverse = true;
  return out;
}

/** The SGR parameters of a segment's style, or '' for plain text. */
function sgrParams(segment: Segment): string {
  const params: string[] = [];
  const tone = segment.tone ? TONE_SGR[segment.tone] : '';
  if (tone) params.push(tone);
  if (segment.bold && !params.some(p => p.split(';').includes('1'))) params.push('1');
  if (segment.dim && !params.some(p => p.split(';').includes('2'))) params.push('2');
  if (segment.reverse) params.push('7');
  return params.join(';');
}

/** One segment's text written with its style, reset at its end. */
function styled(segment: Segment, text: string): string {
  if (!text) return '';
  const params = sgrParams(segment);
  return params ? `${ESC}[${params}m${text}${RESET}` : text;
}

/** The display width of segments laid side by side. */
export function segmentsWidth(segments: readonly Segment[]): number {
  return segments.reduce((w, s) => w + displayWidth(s.text), 0);
}

/** Options of {@link line}. */
export interface LineOptions {
  glyphs?: GlyphSet;
  /** Pad the line with spaces to exactly `width` cells. */
  pad?: boolean;
}

/**
 * Segments laid out on one line of at most `width` cells: the segment that does
 * not fit is cut with an ellipsis and the rest dropped. Each styled segment is
 * reset at its end.
 */
export function line(segments: readonly Segment[], width: number, opts: LineOptions = {}): string {
  const glyphs = opts.glyphs ?? UNICODE_GLYPHS;
  const room = Math.max(0, Math.floor(Number.isFinite(width) ? width : 0));
  let used = 0;
  let out = '';
  for (const segment of segments) {
    const text = stripControls(segment.text);
    const w = displayWidth(text);
    if (w === 0) continue;
    if (used + w <= room) {
      out += styled(segment, text);
      used += w;
      continue;
    }
    const cut = truncate(text, room - used, glyphs);
    out += styled(segment, cut);
    used += displayWidth(cut);
    break;
  }
  if (opts.pad && used < room) out += ' '.repeat(room - used);
  return out;
}

/** A column of {@link columns}: its width, and whether its cells align right. */
export interface Column {
  width: number;
  align?: 'left' | 'right';
}

/** A cell of {@link columns}: text, a segment, or segments. */
export type Cell = string | Segment | readonly Segment[];

function cellSegments(cell: Cell | undefined): Segment[] {
  if (cell === undefined) return [];
  if (typeof cell === 'string') return [seg(cell)];
  if (Array.isArray(cell)) return cell as Segment[];
  return [cell as Segment];
}

/** Options of {@link columns}. */
export interface ColumnsOptions {
  glyphs?: GlyphSet;
  /** Spaces between columns (default 1). */
  gap?: number;
  /** The whole line's width; a row is cut to it (default: the columns' sum). */
  width?: number;
}

/**
 * Rows laid out in columns: each cell is cut to its column's width (with an
 * ellipsis) and padded to it, left- or right-aligned, `gap` spaces apart. The
 * last column is not padded on the right. A row never exceeds `opts.width`
 * (default: the columns' widths and gaps): columns past it are narrowed, then
 * dropped. Returns one line per row.
 */
export function columns(
  rows: readonly (readonly Cell[])[],
  widths: readonly (number | Column)[],
  opts: ColumnsOptions = {},
): string[] {
  const glyphs = opts.glyphs ?? UNICODE_GLYPHS;
  const gap = Math.max(0, Math.floor(opts.gap ?? 1));
  const cols: Column[] = widths.map(w => {
    const c = typeof w === 'number' ? { width: w } : w;
    const width = Number.isFinite(c.width) ? Math.max(0, Math.floor(c.width)) : 0;
    return c.align ? { width, align: c.align } : { width };
  });
  const natural = cols.reduce((sum, c) => sum + c.width, 0) + gap * Math.max(0, cols.length - 1);
  const total = Math.max(
    0,
    Math.floor(Number.isFinite(opts.width) ? (opts.width as number) : natural),
  );
  return rows.map(row => {
    let out = '';
    let used = 0;
    for (let i = 0; i < cols.length; i++) {
      const col = cols[i]!;
      const lead = i > 0 ? gap : 0;
      const width = Math.min(col.width, total - used - lead);
      if (width <= 0) break;
      const segs = cellSegments(row[i]);
      const text = line(segs, width, { glyphs });
      const fill = width - Math.min(width, segmentsWidth(segs));
      const last = i === cols.length - 1;
      out += ' '.repeat(lead);
      if (col.align === 'right') out += ' '.repeat(fill) + text;
      else out += text + (last ? '' : ' '.repeat(fill));
      used += lead + width;
    }
    return out;
  });
}

/** Strips the SGR sequences this module writes, leaving the text. */
export function stripSgr(s: string): string {
  // eslint-disable-next-line no-control-regex
  return s.replace(/\u001b\[[0-9;]*m/g, '');
}

/** A part of a {@link stackedBar}. */
export interface BarPart {
  tone: TuiTone;
  value: number;
}

/**
 * A proportional bar of exactly `width` cells (0 when every value is 0): each
 * part takes a share of the cells by its value (largest remainder), a part with
 * a positive value at least one cell while the width allows, coloured by its
 * tone and filled with the glyph set's fills in turn, so the parts differ by
 * shape where colour is dropped (`color_depth = "none"`).
 */
export function stackedBar(
  parts: readonly BarPart[],
  width: number,
  opts: { glyphs?: GlyphSet } = {},
): string {
  const glyphs = opts.glyphs ?? UNICODE_GLYPHS;
  const room = Math.max(0, Math.floor(Number.isFinite(width) ? width : 0));
  const valid = parts
    .map((p, index) => ({
      ...p,
      index,
      value: Number.isFinite(p.value) && p.value > 0 ? p.value : 0,
    }))
    .filter(p => p.value > 0);
  const total = valid.reduce((s, p) => s + p.value, 0);
  if (room === 0 || total === 0) return '';
  const cells = valid.map(p => {
    const exact = (p.value / total) * room;
    return { p, cells: Math.floor(exact), rest: exact - Math.floor(exact) };
  });
  let left = room - cells.reduce((s, c) => s + c.cells, 0);
  for (const c of [...cells].sort((a, b) => b.rest - a.rest)) {
    if (left <= 0) break;
    c.cells++;
    left--;
  }
  // A visible part keeps at least one cell, taken from the widest part.
  for (const c of cells) {
    if (c.cells > 0) continue;
    const widest = cells.reduce((a, b) => (b.cells > a.cells ? b : a));
    if (widest.cells > 1) {
      widest.cells--;
      c.cells++;
    }
  }
  return cells
    .map((c, i) =>
      styled(
        seg('', c.p.tone),
        (glyphs.barFills[i % glyphs.barFills.length] ?? '#').repeat(c.cells),
      ),
    )
    .join('');
}

/** A headline figure of {@link kpis}. */
export interface Kpi {
  label: unknown;
  value: unknown;
  tone?: TuiTone;
}

/**
 * Headline figures on one line of at most `width` cells: `label value`, the
 * label muted, the value bold in its tone, items two spaces apart. Items that
 * do not fit are left out whole; the first is cut if even it does not fit.
 */
export function kpis(
  items: readonly Kpi[],
  width: number,
  opts: { glyphs?: GlyphSet } = {},
): string {
  const glyphs = opts.glyphs ?? UNICODE_GLYPHS;
  const room = Math.max(0, Math.floor(Number.isFinite(width) ? width : 0));
  const groups = items.map(item => [
    seg(item.label, 'muted'),
    seg(' '),
    seg(item.value, item.tone ?? 'heading', { bold: true }),
  ]);
  const out: Segment[] = [];
  for (const group of groups) {
    const extra = (out.length ? 2 : 0) + segmentsWidth(group);
    if (out.length && segmentsWidth(out) + extra > room) break;
    if (out.length) out.push(seg('  '));
    out.push(...group);
  }
  return line(out, room, { glyphs });
}
