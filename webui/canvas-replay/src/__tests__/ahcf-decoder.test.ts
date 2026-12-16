/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  AHCF_FLAG_HAS_MED_LOD_RASTER,
  AHCF_FLAG_UTF8_GRAPHEME_POOL,
  AHCF_GRAPHEME_POOL_BIT,
  AHCF_HEADER_SIZE,
  AHCF_VERSION,
  AhcfDecodeError,
  CELL_ATTR_BOLD,
  CELL_ATTR_CONTINUATION,
  CELL_ATTR_ITALIC,
  CELL_ATTR_UNDERLINE,
  CELL_ATTR_WIDE,
  computeMedLodRaster,
  decodeKeyframe,
  decodeMedLodRasterForTime,
  encodeAhcfChunk,
  extractPlainText,
  findKeyframeIndex,
  packRgba,
  parseAhcfChunk,
  seekAhcfChunk,
} from '../codec/ahcf';
import {
  AHCR_BLOB_ALIGNMENT,
  AHCR_HEADER_SIZE,
  AHCR_VERSION,
  AhcrDecodeError,
  encodeAhcrContainer,
  parseAhcrHeader,
  parseAhcrToc,
} from '../codec/ahcr';
import { ManifestParseError, parseReplayManifest } from '../codec/manifest';
import {
  decodeThroughputSeries,
  encodeThroughputSeries,
  sampleThroughputSeries,
} from '../codec/throughput';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';

function writeAsciiRow(codepoints: Uint32Array, cols: number, row: number, text: string): void {
  const base = row * cols;
  for (let i = 0; i < text.length && i < cols; i++) {
    codepoints[base + i] = text.charCodeAt(i);
  }
}

describe('AHCF v1 binary codec & seek engine', () => {
  it('encodes and decodes exact 32-byte header, planar RLE keyframes, grapheme pool, and Med-LOD raster', () => {
    const cols = 16;
    const rows = 4;
    const cells = cols * rows;
    const codepoints = new Uint32Array(cells).fill(0x20);
    const fgRgba = new Uint32Array(cells);
    const bgRgba = new Uint32Array(cells);
    const attrs = new Uint8Array(cells);

    const green = packRgba(16, 185, 129, 255);
    const darkBg = packRgba(30, 41, 59, 255);

    writeAsciiRow(codepoints, cols, 0, 'Hello AHCF v1!');
    // Put a multi-codepoint emoji from grapheme pool at row 1, col 0 with wide+continuation attrs
    codepoints[cols + 0] = (AHCF_GRAPHEME_POOL_BIT | 0) >>> 0;
    attrs[cols + 0] = CELL_ATTR_WIDE | CELL_ATTR_BOLD;
    codepoints[cols + 1] = 0;
    attrs[cols + 1] = CELL_ATTR_CONTINUATION;
    writeAsciiRow(codepoints, cols, 1, '  OK');
    // Restore emoji at col 0..1 after writeAsciiRow overwrote leading spaces
    codepoints[cols + 0] = (AHCF_GRAPHEME_POOL_BIT | 0) >>> 0;
    codepoints[cols + 1] = 0;

    fgRgba.fill(green, 0, 14);
    bgRgba.fill(darkBg, 0, 14);
    attrs[0] = CELL_ATTR_BOLD | CELL_ATTR_ITALIC | CELL_ATTR_UNDERLINE;

    const baseTsMs = 1797302100000;
    const chunkBytes = encodeAhcfChunk({
      baseTsMs,
      includeMedLodRaster: true,
      graphemePool: ['🚀', '👨‍👩‍👧‍👦'],
      frames: [
        {
          kind: 'keyframe',
          frame: {
            relTsMs: 0,
            cols,
            rows,
            cursor: { col: 14, row: 0, visible: true, style: 'beam' },
            altScreen: true,
            codepoints,
            fgRgba,
            bgRgba,
            attrs,
          },
        },
      ],
    });

    // Verify exact 32-byte §4.4 header bytes
    expect(String.fromCharCode(...chunkBytes.subarray(0, 4))).toBe('AHCF');
    const view = new DataView(chunkBytes.buffer, chunkBytes.byteOffset, chunkBytes.byteLength);
    expect(view.getUint16(4, true)).toBe(AHCF_VERSION);
    expect(view.getUint16(6, true)).toBe(
      AHCF_FLAG_HAS_MED_LOD_RASTER | AHCF_FLAG_UTF8_GRAPHEME_POOL,
    );
    expect(Number(view.getBigUint64(8, true))).toBe(baseTsMs);
    expect(view.getUint32(16, true)).toBe(1);
    expect(view.getUint32(20, true)).toBe(0);
    expect(view.getUint32(24, true)).toBe(AHCF_HEADER_SIZE);
    expect(view.getUint32(28, true)).toBeGreaterThan(AHCF_HEADER_SIZE);

    const parsed = parseAhcfChunk(chunkBytes);
    expect(parsed.header.hasMedLodRaster).toBe(true);
    expect(parsed.header.hasGraphemePool).toBe(true);
    expect(parsed.graphemePool).toEqual(['🚀', '👨‍👩‍👧‍👦']);

    const grid = decodeKeyframe(parsed, 0);
    expect(grid.cols).toBe(cols);
    expect(grid.rows).toBe(rows);
    expect(grid.tsMs).toBe(baseTsMs);
    expect(grid.altScreen).toBe(true);
    expect(grid.cursor).toEqual({ col: 14, row: 0, visible: true, style: 'beam' });
    expect(Array.from(grid.codepoints)).toEqual(Array.from(codepoints));
    expect(Array.from(grid.fgRgba)).toEqual(Array.from(fgRgba));
    expect(Array.from(grid.bgRgba)).toEqual(Array.from(bgRgba));
    expect(Array.from(grid.attrs)).toEqual(Array.from(attrs));

    const plainText = extractPlainText(grid);
    expect(plainText.split('\n')[0]).toBe('Hello AHCF v1!');
    expect(plainText.split('\n')[1]).toBe('🚀OK');

    // Verify LOD-aware Med-LOD raster decoder matches computed raster bit-for-bit
    const directRaster = decodeMedLodRasterForTime(parsed, baseTsMs);
    const expectedRaster = computeMedLodRaster(grid);
    expect(directRaster.cols).toBe(Math.ceil(cols / 2));
    expect(directRaster.rows).toBe(rows);
    expect(Array.from(directRaster.coverage)).toEqual(Array.from(expectedRaster.coverage));
    expect(Array.from(directRaster.rgb565)).toEqual(Array.from(expectedRaster.rgb565));
  });

  it('seeks via O(log K) keyframe binary search, sparse row deltas, scroll_up_lines, and resize keyframes', () => {
    const baseTsMs = 1000000;
    const cols0 = 20;
    const rows0 = 4;
    const cp0 = new Uint32Array(cols0 * rows0).fill(0x20);
    writeAsciiRow(cp0, cols0, 0, 'line-0');
    writeAsciiRow(cp0, cols0, 1, 'line-1');
    writeAsciiRow(cp0, cols0, 2, 'line-2');
    writeAsciiRow(cp0, cols0, 3, 'line-3');

    const cols1 = 30;
    const rows1 = 5;
    const cp1 = new Uint32Array(cols1 * rows1).fill(0x20);
    writeAsciiRow(cp1, cols1, 0, 'resized-30x5');

    const red = packRgba(239, 68, 68, 255);
    const deltaText = 'line-4-scrolled';
    const dCp = Uint32Array.from(deltaText, ch => ch.charCodeAt(0));
    const dFg = new Uint32Array(dCp.length).fill(red);
    const dBg = new Uint32Array(dCp.length);
    const dAttrs = new Uint8Array(dCp.length).fill(CELL_ATTR_BOLD);

    const bytes = encodeAhcfChunk({
      baseTsMs,
      includeMedLodRaster: false,
      frames: [
        {
          kind: 'keyframe',
          frame: {
            relTsMs: 0,
            cols: cols0,
            rows: rows0,
            cursor: { col: 6, row: 3, visible: true, style: 'block' },
            codepoints: cp0,
            fgRgba: new Uint32Array(cols0 * rows0),
            bgRgba: new Uint32Array(cols0 * rows0),
            attrs: new Uint8Array(cols0 * rows0),
          },
        },
        {
          kind: 'delta',
          frame: {
            relTsMs: 500,
            cursor: { col: 15, row: 3, visible: true, style: 'underline' },
            scrollUpLines: 1,
            dirtyRows: [
              {
                rowIdx: 3,
                spans: [
                  {
                    startCol: 0,
                    codepoints: dCp,
                    fgRgba: dFg,
                    bgRgba: dBg,
                    attrs: dAttrs,
                  },
                ],
              },
            ],
          },
        },
        {
          kind: 'keyframe',
          frame: {
            relTsMs: 2000,
            cols: cols1,
            rows: rows1,
            cursor: { col: 12, row: 0, visible: false, style: 'beam' },
            codepoints: cp1,
            fgRgba: new Uint32Array(cols1 * rows1),
            bgRgba: new Uint32Array(cols1 * rows1),
            attrs: new Uint8Array(cols1 * rows1),
          },
        },
      ],
    });

    const parsed = parseAhcfChunk(bytes);
    expect(findKeyframeIndex(parsed, baseTsMs - 50)).toBe(0);
    expect(findKeyframeIndex(parsed, baseTsMs + 1999)).toBe(0);
    expect(findKeyframeIndex(parsed, baseTsMs + 2000)).toBe(1);

    // At t = +200ms (before delta at +500ms)
    const g0 = seekAhcfChunk(parsed, baseTsMs + 200);
    expect(extractPlainText(g0)).toBe('line-0\nline-1\nline-2\nline-3');
    expect(g0.cursor).toEqual({ col: 6, row: 3, visible: true, style: 'block' });

    // At t = +750ms (after scroll_up_lines=1 + dirty row 3 delta)
    const g1 = seekAhcfChunk(parsed, baseTsMs + 750, g0);
    expect(extractPlainText(g1)).toBe('line-1\nline-2\nline-3\nline-4-scrolled');
    expect(g1.cursor).toEqual({ col: 15, row: 3, visible: true, style: 'underline' });
    expect(g1.fgRgba[3 * cols0 + 0]).toBe(red);
    expect(g1.attrs[3 * cols0 + 0]).toBe(CELL_ATTR_BOLD);

    // At t = +2500ms (after resize keyframe to 30x5)
    const g2 = seekAhcfChunk(parsed, baseTsMs + 2500, g1);
    expect(g2.cols).toBe(30);
    expect(g2.rows).toBe(5);
    expect(extractPlainText(g2).split('\n')[0]).toBe('resized-30x5');
    expect(g2.cursor).toEqual({ col: 12, row: 0, visible: false, style: 'beam' });
  });

  it('rejects corrupted magic, unsupported version, and truncated chunks', () => {
    expect(() => parseAhcfChunk(new Uint8Array(10))).toThrow(AhcfDecodeError);
    const badMagic = new Uint8Array(32);
    badMagic.set([0x41, 0x48, 0x52, 0x43], 0); // AHRC instead of AHCF
    expect(() => parseAhcfChunk(badMagic)).toThrow(AhcfDecodeError);

    const badVer = new Uint8Array(32);
    badVer.set([0x41, 0x48, 0x43, 0x46], 0);
    new DataView(badVer.buffer).setUint16(4, 99, true);
    expect(() => parseAhcfChunk(badVer)).toThrow(AhcfDecodeError);
  });
});

describe('AHCR v1 single-file container & replay-manifest.json parser', () => {
  it('round-trips AHCR v1 24-byte header, 4 KiB-aligned blobs, and raw/gzip TOC', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 7,
      sessionCount: 3,
      buildAhrc: false,
    });

    for (const compressToc of [false, true]) {
      const packed = await encodeAhcrContainer(fixture.manifest, fixture.files, {
        compressToc,
        compression: 'none',
      });

      const header = parseAhcrHeader(packed.bytes.subarray(0, AHCR_HEADER_SIZE));
      expect(header.version).toBe(AHCR_VERSION);
      expect(header.tocOffset % AHCR_BLOB_ALIGNMENT).toBe(0);
      expect(header.tocOffset + header.tocLength).toBe(packed.bytes.byteLength);

      const tocSlice = packed.bytes.subarray(header.tocOffset, header.tocOffset + header.tocLength);
      const toc = await parseAhcrToc(tocSlice, header.flags);
      expect(toc.manifest_offset % AHCR_BLOB_ALIGNMENT).toBe(0);

      for (const entry of Object.values(toc.entries)) {
        expect(entry.offset % AHCR_BLOB_ALIGNMENT).toBe(0);
      }

      const manifestBytes = packed.bytes.subarray(
        toc.manifest_offset,
        toc.manifest_offset + toc.manifest_length,
      );
      const parsedManifest = parseReplayManifest(new TextDecoder().decode(manifestBytes));
      expect(parsedManifest.schema_version).toBe(1);
      expect(parsedManifest.sessions).toHaveLength(3);
      expect(parsedManifest.container.mode).toBe('ahrc');
    }
  });

  it('rejects invalid AHCR header magic and invalid replay-manifest.json fields', () => {
    const bad = new Uint8Array(24);
    bad.set([0x41, 0x48, 0x43, 0x46], 0); // AHCF instead of AHCR
    expect(() => parseAhcrHeader(bad)).toThrow(AhcrDecodeError);

    expect(() => parseReplayManifest('not json')).toThrow(ManifestParseError);
    expect(() => parseReplayManifest({ schema_version: 2 })).toThrow(ManifestParseError);
  });

  it('encodes, decodes, and O(1) samples Far-LOD throughput series', () => {
    const raw = new Uint32Array([0, 1024, 65536, 262144]);
    const bin = encodeThroughputSeries(raw);
    const decoded = decodeThroughputSeries(bin);
    expect(Array.from(decoded)).toEqual(Array.from(raw));

    expect(sampleThroughputSeries(decoded, 250, 1000, 999)).toEqual({
      bytesPerSec: 0,
      normalizedHeat: 0,
    });
    const s1 = sampleThroughputSeries(decoded, 250, 1000, 1250);
    expect(s1.bytesPerSec).toBe(1024);
    expect(s1.normalizedHeat).toBeCloseTo(Math.log2(1025) / 18, 6);
    const s3 = sampleThroughputSeries(decoded, 250, 1000, 1800);
    expect(s3.bytesPerSec).toBe(262144);
    expect(s3.normalizedHeat).toBe(1);
  });
});
