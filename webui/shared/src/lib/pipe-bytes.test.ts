/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  countLines,
  formatHexLine,
  BYTES_PER_KB,
  exactBytes,
  formatBytes,
  pipeBytesTitle,
  hexDump,
  hexLines,
  isTextBytes,
  pipeView,
} from './pipe-bytes';

const enc = (text: string) => new TextEncoder().encode(text);

describe('isTextBytes', () => {
  it('accepts UTF-8 text with tabs, newlines, CR and SGR colour', () => {
    expect(isTextBytes(enc('a\tb\r\nc — ü\n'))).toBe(true);
    expect(isTextBytes(enc('\x1b[1;31merror\x1b[0m: x\n'))).toBe(true);
  });

  it('rejects NUL, other control characters, non-SGR escapes and invalid UTF-8', () => {
    expect(isTextBytes(new Uint8Array([0x61, 0x00, 0x62]))).toBe(false);
    expect(isTextBytes(enc('a\x07b'))).toBe(false);
    expect(isTextBytes(enc('\x1b[2Jclear'))).toBe(false);
    expect(isTextBytes(new Uint8Array([0x1f, 0x8b, 0x08, 0x00]))).toBe(false);
    expect(isTextBytes(new Uint8Array([0xc3, 0x28]))).toBe(false);
  });

  it('accepts a multi-byte character cut at the end of a capture', () => {
    const bytes = enc('naïve ü');
    expect(isTextBytes(bytes.subarray(0, bytes.length - 1))).toBe(true);
  });
});

describe('hex dump', () => {
  it('formats hexdump -C lines: offset, two groups of 8, ASCII column', () => {
    const bytes = new Uint8Array([
      0x7f, 0x45, 0x4c, 0x46, 0x02, 0x01, 0x01, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0x41, 0x0a,
    ]);
    expect(hexDump(bytes).split('\n')).toEqual([
      '00000000  7f 45 4c 46 02 01 01 00  00 00 00 00 00 00 00 00  |.ELF............|',
      '00000010  41 0a                                             |A.|',
      '00000012',
    ]);
  });

  it('falls back to 8 bytes a line in two groups of 4, offsets still correct', () => {
    const bytes = new Uint8Array([...'ABCDEFGHIJ'].map(c => c.charCodeAt(0)));
    expect(hexDump(bytes, 4096, 8).split('\n')).toEqual([
      '00000000  41 42 43 44  45 46 47 48  |ABCDEFGH|',
      '00000008  49 4a                     |IJ|',
      '0000000a',
    ]);
  });

  it('collapses repeated rows into one * line, as hexdump -C', () => {
    const bytes = new Uint8Array(64);
    bytes[0] = 0x41;
    expect(hexDump(bytes).split('\n')).toEqual([
      '00000000  41 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00  |A...............|',
      '00000010  00 00 00 00 00 00 00 00  00 00 00 00 00 00 00 00  |................|',
      '*',
      '00000040',
    ]);
  });

  it('shows the first 4 KiB and counts the rest', () => {
    const bytes = Uint8Array.from({ length: 5000 }, (_, i) => i % 251);
    const view = pipeView(bytes);
    expect(view.kind).toBe('binary');
    if (view.kind !== 'binary') return;
    expect(view.lines).toHaveLength(256);
    expect(view.lines[255]!.offset).toBe('00000ff0');
    expect(view.moreBytes).toBe(5000 - 4096);
    expect(formatHexLine(hexLines(bytes, 16)[0]!)).toHaveLength(78);
  });
});

describe('text view and counters', () => {
  it('shows whole lines up to the limit, SGR removed', () => {
    const text = Array.from({ length: 10 }, (_, i) => `\x1b[32mline ${i}\x1b[0m`).join('\n');
    const view = pipeView(enc(`${text}\n`), 40);
    expect(view.kind).toBe('text');
    if (view.kind !== 'text') return;
    expect(view.lines).toEqual(['line 0', 'line 1']);
    expect(view.totalLines).toBe(10);
    expect(view.moreBytes).toBeGreaterThan(0);
  });

  it('counts lines', () => {
    expect(countLines(enc('a\nb\n'))).toBe(2);
    expect(countLines(enc('a\nb'))).toBe(2);
  });
});

describe('formatBytes (FST-B-33: ~2 significant digits, `~` when rounded, KB = 1024)', () => {
  it('uses 1024 bytes a KB, as the other byte displays of the WebUI', () => {
    expect(BYTES_PER_KB).toBe(1024);
  });

  it.each([
    // The spec's examples.
    [213, '213 B'],
    [1229, '~1.2 KB'],
    [14 * 1024 + 300, '~14 KB'],
    [Math.round(3.4 * 1024 * 1024), '~3.4 MB'],
    // Exact values carry no `~`.
    [0, '0 B'],
    [1, '1 B'],
    [1024, '1 KB'],
    [1536, '1.5 KB'],
    [14 * 1024, '14 KB'],
    [1024 * 1024, '1 MB'],
    [5 * 1024 ** 3, '5 GB'],
    // Boundaries.
    [999, '999 B'],
    [1000, '1000 B'],
    [1023, '1023 B'],
    [1025, '~1.0 KB'],
    [10 * 1024 - 1, '~10 KB'],
    [137 * 1024 + 100, '~137 KB'],
    // Rounds up to 1024 KB: the next unit.
    [1024 * 1024 - 1, '~1.0 MB'],
  ])('%d bytes → %s', (bytes, label) => {
    expect(formatBytes(bytes)).toBe(label);
  });

  it('gives the exact facts for the tooltip', () => {
    expect(exactBytes(1)).toBe('1 byte');
    expect(exactBytes(10240)).toBe('10,240 bytes');
    expect(pipeBytesTitle({ bytes: 1234, lines: 42 })).toBe('1,234 bytes · ~309 tokens · 42 lines');
    expect(pipeBytesTitle({ bytes: 10, binary: true })).toBe('10 bytes · ~3 tokens · binary');
  });
});
