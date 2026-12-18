/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The bytes on a pipe (Agent-Activity-TUI-PRD "Pipeline Byte Indicators" and
 * "Output Inspection Modal"; activity-feed-gui.md FST-B-22/32/33): THE byte format
 * of the activity feed (`formatBytes`: the inlay counter after a `|`, output
 * sizes, the inspector's header), its tooltip facts, and what a click on a
 * counter shows — text when the bytes decode
 * as UTF-8 with no control characters other than tab, newline, carriage
 * return and ANSI colour (SGR) sequences, else a hex dump (`hexdump -C`
 * layout: an 8-hex-digit offset, 16 bytes per line in two groups of 8, an
 * ASCII column with `.` for non-printable bytes). Both show the first
 * 4 KiB and say how many bytes are left.
 *
 * The unit symbols (`B`, `KB`, …) stay as they are in every locale; the
 * tooltip's words are messages.
 */

import { format, t, tn } from '../l10n';

/** How much of a pipe a panel shows: 4 KiB (256 hex lines). */
export const PIPE_PREVIEW_BYTES = 4096;

/** Bytes per KB: 1024, as every other byte display of the WebUI (`1 KB` = 1,024 bytes). */
export const BYTES_PER_KB = 1024;

const UNITS = ['B', 'KB', 'MB', 'GB', 'TB'] as const;

/**
 * THE human-friendly byte count (FST-B-33): bytes below 1 KB exactly
 * (`0 B`, `213 B`, `1023 B`); above, about two significant digits in the
 * largest unit that keeps the value ≥ 1 (KB = 1024 bytes, `BYTES_PER_KB`):
 * one decimal under 10 (`1.2 KB`, `3.4 MB`), whole numbers from 10
 * (`14 KB`, `137 KB`), and `~` in front when the value shown is not exact
 * (`~1.2 KB`, but `1 KB` for 1,024 bytes and `14 KB` for 14,336). A value
 * that rounds up to 1024 moves to the next unit (`~1.0 MB`). The exact
 * count goes in the tooltip (`exactBytes`).
 */
export function formatBytes(bytes: number): string {
  const n = Math.max(0, Math.round(bytes));
  if (n < BYTES_PER_KB) return `${n} B`;
  let unit = 0;
  let scale = 1;
  while (unit < UNITS.length - 1 && n >= scale * BYTES_PER_KB) {
    unit++;
    scale *= BYTES_PER_KB;
  }
  const decimals = (v: number) => (v < 10 ? 1 : 0);
  let value = n / scale;
  let shown = Number(value.toFixed(decimals(value)));
  if (shown >= BYTES_PER_KB && unit < UNITS.length - 1) {
    unit++;
    scale *= BYTES_PER_KB;
    value = n / scale;
    shown = Number(value.toFixed(decimals(value)));
  }
  const exact = shown * scale === n;
  const text = exact ? String(shown) : shown.toFixed(decimals(shown));
  return `${exact ? '' : '~'}${text} ${UNITS[unit]}`;
}

/** The exact byte count for a tooltip: `1 byte`, `1,234 bytes`. */
export function exactBytes(bytes: number): string {
  const count = bytes;
  return format(tn('{$count :number} byte', '{$count :number} bytes', { count }));
}

/**
 * A pipe counter's tooltip (TUI PRD): exact bytes, estimated tokens, and
 * lines (or `binary`): `1,234 bytes · ~309 tokens · 42 lines`.
 */
export function pipeBytesTitle(facts: {
  bytes: number;
  lines?: number | undefined;
  binary?: boolean | undefined;
}): string {
  const lines = facts.lines;
  const count = estimateTokens(facts.bytes);
  return [
    exactBytes(facts.bytes),
    format(
      tn(
        '~{$count :number} tokens',
        '~{$count :number} tokens',
        { count },
        { comment: 'count: an estimated token count; English says "tokens" even for one' },
      ),
    ),
    facts.binary
      ? format(t({ ctx: 'what a pipe carries: not text' })`binary`)
      : lines !== undefined
        ? lineCountLabel(lines)
        : '',
  ]
    .filter(Boolean)
    .join(' · ');
}

/** A line count, `1 line`, `1,234 lines`: the tooltips' and the facts' one wording. */
export function lineCountLabel(count: number): string {
  return format(tn('{$count :number} line', '{$count :number} lines', { count }));
}

/** Estimated tokens: the usual ~4 bytes a token (the PRD's tooltip "tokens"). */
export function estimateTokens(bytes: number): number {
  return Math.ceil(bytes / 4);
}

/** Newline count, plus one for an unterminated last line (`wc -l` + the tail). */
export function countLines(bytes: Uint8Array): number {
  let n = 0;
  for (const b of bytes) if (b === 0x0a) n++;
  if (bytes.length > 0 && bytes[bytes.length - 1] !== 0x0a) n++;
  return n;
}

/** An ANSI SGR sequence (`ESC [ … m`). */
// eslint-disable-next-line no-control-regex
const SGR = /\x1b\[[0-9;]*m/g;

/**
 * Text, per FST-B-22: valid UTF-8 and no control character except `\t`,
 * `\n`, `\r` and the ESC of an SGR sequence. A multi-byte character cut at
 * the end of a partial capture still counts as text.
 */
export function isTextBytes(bytes: Uint8Array): boolean {
  let text: string;
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(trimPartialUtf8(bytes));
  } catch {
    return false;
  }
  const bare = text.replace(SGR, '');
  for (let i = 0; i < bare.length; i++) {
    const c = bare.charCodeAt(i);
    if (c === 0x09 || c === 0x0a || c === 0x0d) continue;
    if (c < 0x20 || c === 0x7f || (c >= 0x80 && c < 0xa0)) return false;
  }
  return true;
}

/** Drops an incomplete UTF-8 sequence at the very end (a cut capture). */
function trimPartialUtf8(bytes: Uint8Array): Uint8Array {
  let i = bytes.length - 1;
  let continuation = 0;
  while (i >= 0 && continuation < 3 && (bytes[i]! & 0xc0) === 0x80) {
    i--;
    continuation++;
  }
  if (i < 0) return bytes;
  const lead = bytes[i]!;
  const need = lead >= 0xf0 ? 3 : lead >= 0xe0 ? 2 : lead >= 0xc0 ? 1 : 0;
  return need > continuation ? bytes.subarray(0, i) : bytes;
}

export interface TextView {
  kind: 'text';
  /** The shown lines (SGR sequences removed, `\r` dropped). */
  lines: string[];
  /** Lines of the whole content (the gutter's width, FST-B-24). */
  totalLines: number;
  /** Bytes not shown. */
  moreBytes: number;
}

export interface HexLine {
  /** `00000010`. */
  offset: string;
  /**
   * Up to 16 bytes; empty on the closing line (the total length's offset,
   * as `hexdump -C` ends) and on a `*` line.
   */
  bytes: number[];
  /** `*`: the lines up to the next one repeat the line before (`hexdump -C`, `xxd -a`). */
  repeat?: true;
}

export interface HexView {
  kind: 'binary';
  lines: HexLine[];
  /** Bytes not shown. */
  moreBytes: number;
}

export type PipeView = TextView | HexView;

/** A byte as two lower-case hex digits. */
export const hex2 = (b: number) => b.toString(16).padStart(2, '0');

/** The ASCII column's character: printable ASCII as is, anything else `.`. */
export const asciiOf = (b: number) => (b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : '.');

/** Bytes per hex line: 16 (`hexdump -C`), or 8 when the panel is too narrow for 16. */
export type HexWidth = 16 | 8;

/** Characters a hex line takes: offset, two groups, the ASCII column (78 at 16, 44 at 8). */
export const hexLineChars = (perLine: HexWidth) => 14 + 4 * perLine;

/**
 * The hex dump's lines of the first `limit` bytes, `perLine` bytes each.
 * Runs of lines identical to the one before collapse into one `*` line; when
 * the whole content is shown, a closing line gives its length's offset
 * (both as `hexdump -C`).
 */
export function hexLines(
  bytes: Uint8Array,
  limit = PIPE_PREVIEW_BYTES,
  perLine: HexWidth = 16,
): HexLine[] {
  const end = Math.min(bytes.length, limit);
  const out: HexLine[] = [];
  const offset = (at: number) => at.toString(16).padStart(8, '0');
  let previous: number[] | null = null;
  let starred = false;
  for (let at = 0; at < end; at += perLine) {
    const row = Array.from(bytes.subarray(at, Math.min(at + perLine, end)));
    const same =
      previous !== null &&
      row.length === perLine &&
      previous.length === perLine &&
      row.every((b, k) => b === previous![k]);
    previous = row;
    if (same) {
      if (!starred) out.push({ offset: offset(at), bytes: [], repeat: true });
      starred = true;
      continue;
    }
    starred = false;
    out.push({ offset: offset(at), bytes: row });
  }
  if (end === bytes.length && end > 0) out.push({ offset: offset(end), bytes: [] });
  return out;
}

/**
 * One hex line as text, `hexdump -C`'s layout:
 * `00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  |.ELF............|`;
 * at 8 bytes a line, two groups of 4. A short last line keeps the ASCII
 * column aligned.
 */
export function formatHexLine(line: HexLine, perLine: HexWidth = 16): string {
  if (line.repeat) return '*';
  if (line.bytes.length === 0) return line.offset;
  const cells: string[] = [];
  for (let i = 0; i < perLine; i++) {
    const b = line.bytes[i];
    cells.push(b === undefined ? '  ' : hex2(b));
  }
  const left = cells.slice(0, perLine / 2).join(' ');
  const right = cells.slice(perLine / 2).join(' ');
  return `${line.offset}  ${left}  ${right}  |${line.bytes.map(asciiOf).join('')}|`;
}

/** A whole dump as text (Copy, tests). */
export function hexDump(
  bytes: Uint8Array,
  limit = PIPE_PREVIEW_BYTES,
  perLine: HexWidth = 16,
): string {
  return hexLines(bytes, limit, perLine)
    .map(line => formatHexLine(line, perLine))
    .join('\n');
}

/** The text's lines, whole lines up to `limit` raw bytes (at least one line), SGR removed. */
function textView(bytes: Uint8Array, limit: number): TextView {
  const decoder = new TextDecoder('utf-8');
  const all = decoder.decode(trimPartialUtf8(bytes));
  const lines = all.replace(/\n$/, '').split('\n');
  const shown: string[] = [];
  let used = 0;
  const encoder = new TextEncoder();
  for (const line of lines) {
    const size = encoder.encode(line).length + 1;
    if (shown.length > 0 && used + size > limit) break;
    shown.push(line.replace(SGR, '').replace(/\r$/, ''));
    used += size;
  }
  return {
    kind: 'text',
    lines: shown,
    totalLines: lines.length,
    moreBytes: Math.max(0, bytes.length - used),
  };
}

/** What a pipe's panel shows (FST-B-22). */
export function pipeView(
  bytes: Uint8Array,
  limit = PIPE_PREVIEW_BYTES,
  perLine: HexWidth = 16,
): PipeView {
  if (isTextBytes(bytes)) return textView(bytes, limit);
  const lines = hexLines(bytes, limit, perLine);
  return { kind: 'binary', lines, moreBytes: Math.max(0, bytes.length - limit) };
}

/** Base64 to bytes (the fixtures carry binary captures as base64). */
export function bytesFromBase64(base64: string): Uint8Array {
  const raw = atob(base64.replace(/\s+/g, ''));
  const out = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}
