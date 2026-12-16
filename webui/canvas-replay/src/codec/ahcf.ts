/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Binary Frame Chunk (`AHCF` v1) codec, O(log K) keyframe seeker, sparse
 * row-delta applier, Medium-LOD syntax raster extractor, and plain-text grid
 * reader matching `specs/Infinite-Canvas-Session-Replay.md` §4.4.
 */

export const AHCF_MAGIC = [0x41, 0x48, 0x43, 0x46] as const; // "AHCF"
export const AHCF_VERSION = 1;
export const AHCF_HEADER_SIZE = 32;
export const AHCF_KEYFRAME_ENTRY_SIZE = 12;

export const AHCF_FLAG_HAS_MED_LOD_RASTER = 0x0001;
export const AHCF_FLAG_UTF8_GRAPHEME_POOL = 0x0002;

export const AHCF_FRAME_KEYFRAME = 0x01;
export const AHCF_FRAME_DELTA = 0x02;

/** PackedCell.codepoint_or_pool_id bit 31 = index into UTF-8 grapheme pool. */
export const AHCF_GRAPHEME_POOL_BIT = 0x80000000;
export const AHCF_GRAPHEME_INDEX_MASK = 0x7fffffff;

/** Cell SGR attribute bit flags (PackedCell.attrs: u8). */
export const CELL_ATTR_BOLD = 1 << 0;
export const CELL_ATTR_DIM = 1 << 1;
export const CELL_ATTR_ITALIC = 1 << 2;
export const CELL_ATTR_UNDERLINE = 1 << 3;
export const CELL_ATTR_INVERSE = 1 << 4;
export const CELL_ATTR_WIDE = 1 << 5;
export const CELL_ATTR_CONTINUATION = 1 << 6;

/** Cursor flags bit layout. */
export const CURSOR_FLAG_VISIBLE = 1 << 0;
export const CURSOR_STYLE_MASK = 0x06;
export const CURSOR_STYLE_SHIFT = 1;

/** Mode flags bit layout. */
export const MODE_FLAG_ALT_SCREEN = 1 << 0;

export type CursorStyle = 'block' | 'beam' | 'underline';

export interface CursorState {
  col: number;
  row: number;
  visible: boolean;
  style: CursorStyle;
}

export interface AhcfHeader {
  version: number;
  flags: number;
  hasMedLodRaster: boolean;
  hasGraphemePool: boolean;
  baseTsMs: number;
  keyframeCount: number;
  deltaCount: number;
  indexTableOffset: number;
  graphemePoolOffset: number;
}

export interface KeyframeIndexEntry {
  relTsMs: number;
  payloadOffset: number;
  firstDeltaIdx: number;
}

/**
 * Pre-computed Medium-LOD raster: `(Math.ceil(cols / 2) × rows)` 2-cell blocks,
 * storing 4-bit coverage (`0..15`) and dominant `RGB565` color per block.
 */
export interface MedLodRaster {
  cols: number;
  rows: number;
  /** Length = cols * rows; each value in 0..15. */
  coverage: Uint8Array;
  /** Length = cols * rows; each value is 16-bit RGB565. */
  rgb565: Uint16Array;
}

export interface TerminalCellGrid {
  cols: number;
  rows: number;
  /** Global replay timestamp (ms) of the last applied keyframe/delta. */
  tsMs: number;
  cursor: CursorState;
  altScreen: boolean;
  /** Planar cell arrays, each of length `cols * rows`. */
  codepoints: Uint32Array;
  fgRgba: Uint32Array;
  bgRgba: Uint32Array;
  attrs: Uint8Array;
  /** Shared reference to the chunk's UTF-8 grapheme pool. */
  graphemePool: readonly string[];
  /** Optional Medium-LOD raster attached to the last decoded keyframe. */
  medLodRaster?: MedLodRaster;
}

export interface ParsedAhcfChunk {
  readonly header: AhcfHeader;
  readonly keyframes: readonly KeyframeIndexEntry[];
  readonly graphemePool: readonly string[];
  readonly bytes: Uint8Array;
  readonly streamEndOffset: number;
}

export class AhcfDecodeError extends Error {
  constructor(message: string) {
    super(`AHCF decode error: ${message}`);
    this.name = 'AhcfDecodeError';
  }
}

export function decodeCursorFlags(flags: number): { visible: boolean; style: CursorStyle } {
  const visible = (flags & CURSOR_FLAG_VISIBLE) !== 0;
  const styleCode = (flags & CURSOR_STYLE_MASK) >> CURSOR_STYLE_SHIFT;
  const style: CursorStyle = styleCode === 1 ? 'beam' : styleCode === 2 ? 'underline' : 'block';
  return { visible, style };
}

export function encodeCursorFlags(visible: boolean, style: CursorStyle): number {
  const styleCode = style === 'beam' ? 1 : style === 'underline' ? 2 : 0;
  return (
    (visible ? CURSOR_FLAG_VISIBLE : 0) | ((styleCode << CURSOR_STYLE_SHIFT) & CURSOR_STYLE_MASK)
  );
}

/** Pack 8-bit RGB channels into 0xAABBGGRR u32 (little-endian RGBA). */
export function packRgba(r: number, g: number, b: number, a = 255): number {
  return (((a & 0xff) << 24) | ((b & 0xff) << 16) | ((g & 0xff) << 8) | (r & 0xff)) >>> 0;
}

/** Unpack 0xAABBGGRR u32 into [r, g, b, a]. */
export function unpackRgba(rgba: number): [number, number, number, number] {
  return [rgba & 0xff, (rgba >>> 8) & 0xff, (rgba >>> 16) & 0xff, (rgba >>> 24) & 0xff];
}

/** Pack 8-bit RGB into RGB565 u16. */
export function rgbToRgb565(r: number, g: number, b: number): number {
  return (((r & 0xf8) << 8) | ((g & 0xfc) << 3) | ((b & 0xf8) >>> 3)) & 0xffff;
}

/** Unpack RGB565 u16 into [r, g, b]. */
export function rgb565ToRgb(rgb565: number): [number, number, number] {
  const r5 = (rgb565 >>> 11) & 0x1f;
  const g6 = (rgb565 >>> 5) & 0x3f;
  const b5 = rgb565 & 0x1f;
  return [(r5 << 3) | (r5 >>> 2), (g6 << 2) | (g6 >>> 4), (b5 << 3) | (b5 >>> 2)];
}

/**
 * Allocate or resize a reusable `TerminalCellGrid`.
 */
export function createTerminalCellGrid(
  cols: number,
  rows: number,
  graphemePool: readonly string[] = [],
): TerminalCellGrid {
  const cellCount = cols * rows;
  const codepoints = new Uint32Array(cellCount);
  codepoints.fill(0x20);
  return {
    cols,
    rows,
    tsMs: 0,
    cursor: { col: 0, row: 0, visible: true, style: 'block' },
    altScreen: false,
    codepoints,
    fgRgba: new Uint32Array(cellCount),
    bgRgba: new Uint32Array(cellCount),
    attrs: new Uint8Array(cellCount),
    graphemePool,
  };
}

function ensureGridCapacity(
  grid: TerminalCellGrid | undefined,
  cols: number,
  rows: number,
  graphemePool: readonly string[],
): TerminalCellGrid {
  const cellCount = cols * rows;
  if (grid && grid.codepoints.length === cellCount) {
    grid.cols = cols;
    grid.rows = rows;
    grid.graphemePool = graphemePool;
    return grid;
  }
  return createTerminalCellGrid(cols, rows, graphemePool);
}

/**
 * Parse an uncompressed `AHCF` v1 binary chunk's header, keyframe offset table,
 * and optional UTF-8 grapheme pool without decoding frame payloads yet.
 */
export function parseAhcfChunk(bytes: Uint8Array): ParsedAhcfChunk {
  if (bytes.byteLength < AHCF_HEADER_SIZE) {
    throw new AhcfDecodeError(
      `chunk truncated: expected at least ${AHCF_HEADER_SIZE} bytes, got ${bytes.byteLength}`,
    );
  }
  if (
    bytes[0] !== AHCF_MAGIC[0] ||
    bytes[1] !== AHCF_MAGIC[1] ||
    bytes[2] !== AHCF_MAGIC[2] ||
    bytes[3] !== AHCF_MAGIC[3]
  ) {
    throw new AhcfDecodeError('invalid AHCF magic bytes');
  }

  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = view.getUint16(4, true);
  if (version !== AHCF_VERSION) {
    throw new AhcfDecodeError(`unsupported AHCF version ${version}; expected ${AHCF_VERSION}`);
  }
  const flags = view.getUint16(6, true);
  const baseTsBig = view.getBigUint64(8, true);
  if (baseTsBig > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new AhcfDecodeError('base_ts_ms exceeds Number.MAX_SAFE_INTEGER');
  }
  const baseTsMs = Number(baseTsBig);
  const keyframeCount = view.getUint32(16, true);
  const deltaCount = view.getUint32(20, true);
  const indexTableOffset = view.getUint32(24, true);
  const graphemePoolOffset = view.getUint32(28, true);

  const indexTableBytes = keyframeCount * AHCF_KEYFRAME_ENTRY_SIZE;
  if (
    indexTableOffset < AHCF_HEADER_SIZE ||
    indexTableOffset + indexTableBytes > bytes.byteLength
  ) {
    throw new AhcfDecodeError('keyframe index table out of bounds');
  }

  const keyframes: KeyframeIndexEntry[] = new Array<KeyframeIndexEntry>(keyframeCount);
  let idxPos = indexTableOffset;
  for (let i = 0; i < keyframeCount; i++) {
    const relTsMs = view.getUint32(idxPos, true);
    const payloadOffset = view.getUint32(idxPos + 4, true);
    const firstDeltaIdx = view.getUint32(idxPos + 8, true);
    idxPos += AHCF_KEYFRAME_ENTRY_SIZE;

    if (payloadOffset >= bytes.byteLength) {
      throw new AhcfDecodeError(`keyframe[${i}] payload_offset ${payloadOffset} out of bounds`);
    }
    if (i > 0 && relTsMs < keyframes[i - 1]!.relTsMs) {
      throw new AhcfDecodeError(`keyframe[${i}] rel_ts_ms is not monotonically non-decreasing`);
    }
    keyframes[i] = { relTsMs, payloadOffset, firstDeltaIdx };
  }

  const hasGraphemePool = (flags & AHCF_FLAG_UTF8_GRAPHEME_POOL) !== 0 && graphemePoolOffset > 0;
  const graphemePool: string[] = [];
  let streamEndOffset = bytes.byteLength;

  if (graphemePoolOffset > 0) {
    if (graphemePoolOffset < AHCF_HEADER_SIZE || graphemePoolOffset + 4 > bytes.byteLength) {
      throw new AhcfDecodeError('grapheme_pool_offset out of bounds');
    }
    streamEndOffset = graphemePoolOffset;
  }

  if (hasGraphemePool) {
    const decoder = new TextDecoder('utf-8', { fatal: true });
    let pos = graphemePoolOffset;
    const count = view.getUint32(pos, true);
    pos += 4;
    for (let i = 0; i < count; i++) {
      if (pos + 2 > bytes.byteLength) {
        throw new AhcfDecodeError(`grapheme pool entry ${i} length truncated`);
      }
      const byteLen = view.getUint16(pos, true);
      pos += 2;
      if (pos + byteLen > bytes.byteLength) {
        throw new AhcfDecodeError(`grapheme pool entry ${i} payload truncated`);
      }
      graphemePool.push(decoder.decode(bytes.subarray(pos, pos + byteLen)));
      pos += byteLen;
    }
  }

  return {
    header: {
      version,
      flags,
      hasMedLodRaster: (flags & AHCF_FLAG_HAS_MED_LOD_RASTER) !== 0,
      hasGraphemePool,
      baseTsMs,
      keyframeCount,
      deltaCount,
      indexTableOffset,
      graphemePoolOffset,
    },
    keyframes,
    graphemePool,
    bytes,
    streamEndOffset,
  };
}

/**
 * Binary search the Keyframe Offset Table (`O(log K)`) for the last keyframe
 * whose timestamp is `<= targetTsMs`. Returns `0` if `targetTsMs` precedes the
 * first keyframe, or `-1` if the chunk has zero keyframes.
 */
export function findKeyframeIndex(chunk: ParsedAhcfChunk, targetTsMs: number): number {
  const kfs = chunk.keyframes;
  const count = kfs.length;
  if (count === 0) return -1;

  const relTarget = targetTsMs - chunk.header.baseTsMs;
  if (relTarget <= kfs[0]!.relTsMs) {
    return 0;
  }

  let lo = 0;
  let hi = count - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >>> 1;
    if (kfs[mid]!.relTsMs <= relTarget) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return lo;
}

/** Decode a tagged planar RLE stream of `u32` values into `dest`. Returns new byte offset. */
function decodeRleU32(
  bytes: Uint8Array,
  view: DataView,
  offset: number,
  dest: Uint32Array,
  count: number,
  endOffset: number,
): number {
  let pos = offset;
  let written = 0;
  while (written < count) {
    if (pos >= endOffset) {
      throw new AhcfDecodeError('RLE u32 stream truncated');
    }
    const tag = bytes[pos++]!;
    const runLen = (tag & 0x7f) + 1;
    if (written + runLen > count) {
      throw new AhcfDecodeError(`RLE u32 overrun: ${written + runLen} > ${count}`);
    }
    if ((tag & 0x80) !== 0) {
      if (pos + 4 > endOffset) {
        throw new AhcfDecodeError('RLE u32 repeat value truncated');
      }
      const val = view.getUint32(pos, true);
      pos += 4;
      dest.fill(val, written, written + runLen);
      written += runLen;
    } else {
      const byteLen = runLen * 4;
      if (pos + byteLen > endOffset) {
        throw new AhcfDecodeError('RLE u32 literal run truncated');
      }
      for (let i = 0; i < runLen; i++) {
        dest[written++] = view.getUint32(pos, true);
        pos += 4;
      }
    }
  }
  return pos;
}

/** Skip a tagged planar RLE stream of `u32` values without materializing cells. */
function skipRleU32(bytes: Uint8Array, offset: number, count: number, endOffset: number): number {
  let pos = offset;
  let written = 0;
  while (written < count) {
    if (pos >= endOffset) {
      throw new AhcfDecodeError('RLE u32 stream truncated while skipping');
    }
    const tag = bytes[pos++]!;
    const runLen = (tag & 0x7f) + 1;
    if (written + runLen > count) {
      throw new AhcfDecodeError('RLE u32 overrun while skipping');
    }
    pos += (tag & 0x80) !== 0 ? 4 : runLen * 4;
    if (pos > endOffset) {
      throw new AhcfDecodeError('RLE u32 payload out of bounds while skipping');
    }
    written += runLen;
  }
  return pos;
}

/** Decode a tagged planar RLE stream of `u8` values into `dest`. Returns new byte offset. */
function decodeRleU8(
  bytes: Uint8Array,
  offset: number,
  dest: Uint8Array,
  count: number,
  endOffset: number,
): number {
  let pos = offset;
  let written = 0;
  while (written < count) {
    if (pos >= endOffset) {
      throw new AhcfDecodeError('RLE u8 stream truncated');
    }
    const tag = bytes[pos++]!;
    const runLen = (tag & 0x7f) + 1;
    if (written + runLen > count) {
      throw new AhcfDecodeError(`RLE u8 overrun: ${written + runLen} > ${count}`);
    }
    if ((tag & 0x80) !== 0) {
      if (pos >= endOffset) {
        throw new AhcfDecodeError('RLE u8 repeat value truncated');
      }
      const val = bytes[pos++]!;
      dest.fill(val, written, written + runLen);
      written += runLen;
    } else {
      if (pos + runLen > endOffset) {
        throw new AhcfDecodeError('RLE u8 literal run truncated');
      }
      dest.set(bytes.subarray(pos, pos + runLen), written);
      pos += runLen;
      written += runLen;
    }
  }
  return pos;
}

function skipRleU8(bytes: Uint8Array, offset: number, count: number, endOffset: number): number {
  let pos = offset;
  let written = 0;
  while (written < count) {
    if (pos >= endOffset) {
      throw new AhcfDecodeError('RLE u8 stream truncated while skipping');
    }
    const tag = bytes[pos++]!;
    const runLen = (tag & 0x7f) + 1;
    if (written + runLen > count) {
      throw new AhcfDecodeError('RLE u8 overrun while skipping');
    }
    pos += (tag & 0x80) !== 0 ? 1 : runLen;
    if (pos > endOffset) {
      throw new AhcfDecodeError('RLE u8 payload out of bounds while skipping');
    }
    written += runLen;
  }
  return pos;
}

function decodeMedLodRasterAt(
  bytes: Uint8Array,
  view: DataView,
  offset: number,
  cols: number,
  rows: number,
  endOffset: number,
): { raster: MedLodRaster; nextOffset: number } {
  const rasterCols = Math.ceil(cols / 2);
  const blockCount = rasterCols * rows;
  const covBytes = Math.ceil(blockCount / 2);
  const rgbBytes = blockCount * 2;
  const byteLen = covBytes + rgbBytes;
  if (offset + byteLen > endOffset) {
    throw new AhcfDecodeError('med_lod_raster truncated');
  }
  const coverage = new Uint8Array(blockCount);
  for (let i = 0; i < blockCount; i++) {
    const packed = bytes[offset + (i >>> 1)]!;
    coverage[i] = (i & 1) === 0 ? packed & 0x0f : (packed >>> 4) & 0x0f;
  }
  const rgb565 = new Uint16Array(blockCount);
  let pos = offset + covBytes;
  for (let i = 0; i < blockCount; i++) {
    rgb565[i] = view.getUint16(pos, true);
    pos += 2;
  }
  return {
    raster: { cols: rasterCols, rows, coverage, rgb565 },
    nextOffset: pos,
  };
}

/**
 * Compute a Medium-LOD `(Math.ceil(cols/2) × rows)` syntax raster from a
 * decoded `TerminalCellGrid`.
 */
export function computeMedLodRaster(grid: TerminalCellGrid): MedLodRaster {
  const rasterCols = Math.ceil(grid.cols / 2);
  const rasterRows = grid.rows;
  const blockCount = rasterCols * rasterRows;
  const coverage = new Uint8Array(blockCount);
  const rgb565 = new Uint16Array(blockCount);

  // Default theme foreground (#E2E8F0) for non-space cells with alpha=0.
  const defaultFg565 = rgbToRgb565(0xe2, 0xe8, 0xf0);

  for (let r = 0; r < rasterRows; r++) {
    const rowBase = r * grid.cols;
    const rasterRowBase = r * rasterCols;
    for (let rc = 0; rc < rasterCols; rc++) {
      const c0 = rc * 2;
      const c1 = c0 + 1;
      let inkCount = 0;
      let dominantColor = defaultFg565;

      for (let c = c0; c <= c1 && c < grid.cols; c++) {
        const idx = rowBase + c;
        const cp = grid.codepoints[idx]!;
        const isInk = cp !== 0 && cp !== 0x20;
        const bg = grid.bgRgba[idx]!;
        const fg = grid.fgRgba[idx]!;
        if (isInk) {
          inkCount++;
          if (fg >>> 24 !== 0) {
            const [red, grn, blu] = unpackRgba(fg);
            dominantColor = rgbToRgb565(red, grn, blu);
          }
        } else if (bg >>> 24 !== 0) {
          inkCount++;
          const [red, grn, blu] = unpackRgba(bg);
          dominantColor = rgbToRgb565(red, grn, blu);
        }
      }

      const outIdx = rasterRowBase + rc;
      coverage[outIdx] = inkCount === 0 ? 0 : inkCount === 1 ? 8 : 15;
      rgb565[outIdx] = inkCount === 0 ? 0 : dominantColor;
    }
  }

  return { cols: rasterCols, rows: rasterRows, coverage, rgb565 };
}

interface DecodedKeyframeInternal {
  grid: TerminalCellGrid;
  nextOffset: number;
}

function decodeKeyframeAt(
  chunk: ParsedAhcfChunk,
  kfIndex: number,
  targetGrid?: TerminalCellGrid,
): DecodedKeyframeInternal {
  const kf = chunk.keyframes[kfIndex];
  if (!kf) {
    throw new AhcfDecodeError(`keyframe index ${kfIndex} out of range`);
  }
  const bytes = chunk.bytes;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const endOffset =
    kfIndex + 1 < chunk.keyframes.length
      ? chunk.keyframes[kfIndex + 1]!.payloadOffset
      : chunk.streamEndOffset;

  let pos = kf.payloadOffset;
  if (pos + 15 > endOffset) {
    throw new AhcfDecodeError(`keyframe[${kfIndex}] header truncated`);
  }
  const kind = bytes[pos++]!;
  if (kind !== AHCF_FRAME_KEYFRAME) {
    throw new AhcfDecodeError(
      `expected keyframe kind 0x01 at offset ${kf.payloadOffset}, got 0x${kind.toString(16)}`,
    );
  }
  const relTsMs = view.getUint32(pos, true);
  pos += 4;
  const cols = view.getUint16(pos, true);
  pos += 2;
  const rows = view.getUint16(pos, true);
  pos += 2;
  const cursorCol = view.getUint16(pos, true);
  pos += 2;
  const cursorRow = view.getUint16(pos, true);
  pos += 2;
  const cursorFlags = bytes[pos++]!;
  const modeFlags = bytes[pos++]!;

  const cellCount = cols * rows;
  const grid = ensureGridCapacity(targetGrid, cols, rows, chunk.graphemePool);
  grid.tsMs = chunk.header.baseTsMs + relTsMs;
  const { visible, style } = decodeCursorFlags(cursorFlags);
  grid.cursor = { col: cursorCol, row: cursorRow, visible, style };
  grid.altScreen = (modeFlags & MODE_FLAG_ALT_SCREEN) !== 0;

  pos = decodeRleU32(bytes, view, pos, grid.codepoints, cellCount, endOffset);
  pos = decodeRleU32(bytes, view, pos, grid.fgRgba, cellCount, endOffset);
  pos = decodeRleU32(bytes, view, pos, grid.bgRgba, cellCount, endOffset);
  pos = decodeRleU8(bytes, pos, grid.attrs, cellCount, endOffset);

  if (chunk.header.hasMedLodRaster) {
    const res = decodeMedLodRasterAt(bytes, view, pos, cols, rows, endOffset);
    grid.medLodRaster = res.raster;
    pos = res.nextOffset;
  } else {
    grid.medLodRaster = undefined;
  }

  return { grid, nextOffset: pos };
}

/**
 * Decode keyframe `kfIndex` into a `TerminalCellGrid`.
 */
export function decodeKeyframe(
  chunk: ParsedAhcfChunk,
  kfIndex: number,
  targetGrid?: TerminalCellGrid,
): TerminalCellGrid {
  return decodeKeyframeAt(chunk, kfIndex, targetGrid).grid;
}

/**
 * LOD-aware Medium-LOD decoder: extracts the pre-computed `med_lod_raster` of
 * the nearest keyframe without materializing the full Close-LOD cell grid when
 * `hasMedLodRaster` is set. Falls back to computing it from cells if absent.
 */
export function decodeMedLodRasterForTime(
  chunk: ParsedAhcfChunk,
  targetTsMs: number,
): MedLodRaster {
  const kfIndex = findKeyframeIndex(chunk, targetTsMs);
  if (kfIndex < 0) {
    throw new AhcfDecodeError('chunk contains zero keyframes');
  }
  if (!chunk.header.hasMedLodRaster) {
    const grid = decodeKeyframe(chunk, kfIndex);
    return computeMedLodRaster(grid);
  }

  const kf = chunk.keyframes[kfIndex]!;
  const bytes = chunk.bytes;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const endOffset =
    kfIndex + 1 < chunk.keyframes.length
      ? chunk.keyframes[kfIndex + 1]!.payloadOffset
      : chunk.streamEndOffset;

  let pos = kf.payloadOffset;
  if (pos + 15 > endOffset) {
    throw new AhcfDecodeError(`keyframe[${kfIndex}] header truncated`);
  }
  const kind = bytes[pos++]!;
  if (kind !== AHCF_FRAME_KEYFRAME) {
    throw new AhcfDecodeError(`expected keyframe kind 0x01, got 0x${kind.toString(16)}`);
  }
  pos += 4; // rel_ts_ms
  const cols = view.getUint16(pos, true);
  pos += 2;
  const rows = view.getUint16(pos, true);
  pos += 2;
  pos += 6; // cursor_col, cursor_row, cursor_flags, mode_flags

  const cellCount = cols * rows;
  pos = skipRleU32(bytes, pos, cellCount, endOffset);
  pos = skipRleU32(bytes, pos, cellCount, endOffset);
  pos = skipRleU32(bytes, pos, cellCount, endOffset);
  pos = skipRleU8(bytes, pos, cellCount, endOffset);

  return decodeMedLodRasterAt(bytes, view, pos, cols, rows, endOffset).raster;
}

function shiftGridRowsUp(grid: TerminalCellGrid, scrollUpLines: number): void {
  if (scrollUpLines <= 0) return;
  const { cols, rows } = grid;
  if (scrollUpLines >= rows) {
    grid.codepoints.fill(0x20);
    grid.fgRgba.fill(0);
    grid.bgRgba.fill(0);
    grid.attrs.fill(0);
    return;
  }
  const shiftCells = scrollUpLines * cols;
  const totalCells = rows * cols;
  const keepCells = totalCells - shiftCells;

  grid.codepoints.copyWithin(0, shiftCells, totalCells);
  grid.fgRgba.copyWithin(0, shiftCells, totalCells);
  grid.bgRgba.copyWithin(0, shiftCells, totalCells);
  grid.attrs.copyWithin(0, shiftCells, totalCells);

  grid.codepoints.fill(0x20, keepCells, totalCells);
  grid.fgRgba.fill(0, keepCells, totalCells);
  grid.bgRgba.fill(0, keepCells, totalCells);
  grid.attrs.fill(0, keepCells, totalCells);
}

/**
 * Seek to any global timestamp `targetTsMs` inside a parsed `AHCF` v1 chunk:
 * 1. `O(log K)` binary search on the Keyframe Offset Table.
 * 2. Decode keyframe into `targetGrid` (reusing typed arrays when dimensions match).
 * 3. Apply consecutive sparse row deltas (`kind = 0x02`) up to `targetTsMs`.
 */
export function seekAhcfChunk(
  chunk: ParsedAhcfChunk,
  targetTsMs: number,
  targetGrid?: TerminalCellGrid,
): TerminalCellGrid {
  const kfIndex = findKeyframeIndex(chunk, targetTsMs);
  if (kfIndex < 0) {
    throw new AhcfDecodeError('chunk contains zero keyframes');
  }

  const { grid, nextOffset } = decodeKeyframeAt(chunk, kfIndex, targetGrid);
  const bytes = chunk.bytes;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const sectionEnd =
    kfIndex + 1 < chunk.keyframes.length
      ? chunk.keyframes[kfIndex + 1]!.payloadOffset
      : chunk.streamEndOffset;

  const relTarget = targetTsMs - chunk.header.baseTsMs;
  let pos = nextOffset;

  while (pos < sectionEnd) {
    if (pos + 14 > sectionEnd) {
      throw new AhcfDecodeError(`sparse delta header truncated at offset ${pos}`);
    }
    const kind = bytes[pos]!;
    if (kind !== AHCF_FRAME_DELTA) {
      throw new AhcfDecodeError(
        `expected delta frame kind 0x02 at offset ${pos}, got 0x${kind.toString(16)}`,
      );
    }
    const relTsMs = view.getUint32(pos + 1, true);
    if (relTsMs > relTarget) {
      break;
    }

    pos += 5;
    const cursorCol = view.getUint16(pos, true);
    pos += 2;
    const cursorRow = view.getUint16(pos, true);
    pos += 2;
    const cursorFlags = bytes[pos++]!;
    const scrollUpLines = view.getUint16(pos, true);
    pos += 2;
    const dirtyRowCount = view.getUint16(pos, true);
    pos += 2;

    if (scrollUpLines > 0) {
      shiftGridRowsUp(grid, scrollUpLines);
    }

    for (let d = 0; d < dirtyRowCount; d++) {
      if (pos + 4 > sectionEnd) {
        throw new AhcfDecodeError('dirty row header truncated');
      }
      const rowIdx = view.getUint16(pos, true);
      pos += 2;
      const spanCount = view.getUint16(pos, true);
      pos += 2;
      if (rowIdx >= grid.rows) {
        throw new AhcfDecodeError(`dirty row_idx ${rowIdx} out of bounds (rows=${grid.rows})`);
      }

      for (let s = 0; s < spanCount; s++) {
        if (pos + 4 > sectionEnd) {
          throw new AhcfDecodeError('dirty span header truncated');
        }
        const startCol = view.getUint16(pos, true);
        pos += 2;
        const len = view.getUint16(pos, true);
        pos += 2;
        if (startCol + len > grid.cols) {
          throw new AhcfDecodeError(
            `dirty span [${startCol}, ${startCol + len}) out of bounds (cols=${grid.cols})`,
          );
        }
        const cellBase = rowIdx * grid.cols + startCol;
        const cellEnd = cellBase + len;
        pos = decodeRleU32(
          bytes,
          view,
          pos,
          grid.codepoints.subarray(cellBase, cellEnd),
          len,
          sectionEnd,
        );
        pos = decodeRleU32(
          bytes,
          view,
          pos,
          grid.fgRgba.subarray(cellBase, cellEnd),
          len,
          sectionEnd,
        );
        pos = decodeRleU32(
          bytes,
          view,
          pos,
          grid.bgRgba.subarray(cellBase, cellEnd),
          len,
          sectionEnd,
        );
        pos = decodeRleU8(bytes, pos, grid.attrs.subarray(cellBase, cellEnd), len, sectionEnd);
      }
    }

    grid.tsMs = chunk.header.baseTsMs + relTsMs;
    const { visible, style } = decodeCursorFlags(cursorFlags);
    grid.cursor = { col: cursorCol, row: cursorRow, visible, style };
  }

  return grid;
}

/**
 * Extract plain UTF-8 text lines from a decoded `TerminalCellGrid`, trimming
 * trailing spaces on each row and resolving UTF-8 grapheme pool indices.
 */
export function extractPlainText(grid: TerminalCellGrid): string {
  const lines: string[] = new Array<string>(grid.rows);
  for (let r = 0; r < grid.rows; r++) {
    const rowBase = r * grid.cols;
    let line = '';
    for (let c = 0; c < grid.cols; c++) {
      const idx = rowBase + c;
      if ((grid.attrs[idx]! & CELL_ATTR_CONTINUATION) !== 0) {
        continue;
      }
      const cp = grid.codepoints[idx]!;
      if ((cp & AHCF_GRAPHEME_POOL_BIT) !== 0) {
        const poolIdx = cp & AHCF_GRAPHEME_INDEX_MASK;
        line += grid.graphemePool[poolIdx] ?? '\uFFFD';
      } else if (cp === 0) {
        line += ' ';
      } else {
        line += String.fromCodePoint(cp);
      }
    }
    lines[r] = line.replace(/\s+$/, '');
  }
  return lines.join('\n');
}

// ---------------------------------------------------------------------------
// AHCF v1 Binary Encoder (for synthetic fixtures & round-trip verification)
// ---------------------------------------------------------------------------

export interface AhcfKeyframeInput {
  relTsMs: number;
  cols: number;
  rows: number;
  cursor: CursorState;
  altScreen?: boolean;
  codepoints: Uint32Array;
  fgRgba: Uint32Array;
  bgRgba: Uint32Array;
  attrs: Uint8Array;
  medLodRaster?: MedLodRaster;
}

export interface AhcfDirtySpanInput {
  startCol: number;
  codepoints: Uint32Array;
  fgRgba: Uint32Array;
  bgRgba: Uint32Array;
  attrs: Uint8Array;
}

export interface AhcfDirtyRowInput {
  rowIdx: number;
  spans: AhcfDirtySpanInput[];
}

export interface AhcfDeltaInput {
  relTsMs: number;
  cursor: CursorState;
  scrollUpLines?: number;
  dirtyRows: AhcfDirtyRowInput[];
}

export interface AhcfEncodeInput {
  baseTsMs: number;
  includeMedLodRaster?: boolean;
  graphemePool?: readonly string[];
  frames: Array<
    { kind: 'keyframe'; frame: AhcfKeyframeInput } | { kind: 'delta'; frame: AhcfDeltaInput }
  >;
}

class BinaryWriter {
  private buf: Uint8Array;
  private view: DataView;
  private len = 0;

  constructor(initialCapacity = 4096) {
    this.buf = new Uint8Array(initialCapacity);
    this.view = new DataView(this.buf.buffer);
  }

  get length(): number {
    return this.len;
  }

  private ensure(extra: number): void {
    if (this.len + extra <= this.buf.byteLength) return;
    let nextCap = this.buf.byteLength * 2;
    while (nextCap < this.len + extra) nextCap *= 2;
    const next = new Uint8Array(nextCap);
    next.set(this.buf.subarray(0, this.len));
    this.buf = next;
    this.view = new DataView(this.buf.buffer);
  }

  writeU8(v: number): void {
    this.ensure(1);
    this.buf[this.len++] = v & 0xff;
  }

  writeU16(v: number): void {
    this.ensure(2);
    this.view.setUint16(this.len, v & 0xffff, true);
    this.len += 2;
  }

  writeU32(v: number): void {
    this.ensure(4);
    this.view.setUint32(this.len, v >>> 0, true);
    this.len += 4;
  }

  writeU64(v: number): void {
    this.ensure(8);
    this.view.setBigUint64(this.len, BigInt(v), true);
    this.len += 8;
  }

  writeBytes(src: Uint8Array): void {
    this.ensure(src.byteLength);
    this.buf.set(src, this.len);
    this.len += src.byteLength;
  }

  toUint8Array(): Uint8Array {
    return this.buf.slice(0, this.len);
  }
}

function encodeRleU32(writer: BinaryWriter, data: Uint32Array): void {
  const n = data.length;
  let i = 0;
  while (i < n) {
    // Check repeat run length (>= 2 identical elements).
    let rep = 1;
    const val = data[i]!;
    while (i + rep < n && rep < 128 && data[i + rep] === val) {
      rep++;
    }
    if (rep >= 2) {
      writer.writeU8(0x80 | (rep - 1));
      writer.writeU32(val);
      i += rep;
      continue;
    }

    // Collect literal run until next >=2 repeat or max 128 items.
    const litStart = i;
    let litLen = 1;
    i++;
    while (i < n && litLen < 128) {
      if (i + 1 < n && data[i] === data[i + 1]) {
        break;
      }
      litLen++;
      i++;
    }
    writer.writeU8(litLen - 1);
    for (let j = 0; j < litLen; j++) {
      writer.writeU32(data[litStart + j]!);
    }
  }
}

function encodeRleU8(writer: BinaryWriter, data: Uint8Array): void {
  const n = data.length;
  let i = 0;
  while (i < n) {
    let rep = 1;
    const val = data[i]!;
    while (i + rep < n && rep < 128 && data[i + rep] === val) {
      rep++;
    }
    if (rep >= 3) {
      writer.writeU8(0x80 | (rep - 1));
      writer.writeU8(val);
      i += rep;
      continue;
    }

    const litStart = i;
    let litLen = 1;
    i++;
    while (i < n && litLen < 128) {
      if (i + 2 < n && data[i] === data[i + 1] && data[i] === data[i + 2]) {
        break;
      }
      litLen++;
      i++;
    }
    writer.writeU8(litLen - 1);
    writer.writeBytes(data.subarray(litStart, litStart + litLen));
  }
}

/**
 * Encode keyframes, sparse row deltas, optional Medium-LOD rasters, and
 * optional UTF-8 grapheme pool into an uncompressed `AHCF` v1 binary chunk.
 */
export function encodeAhcfChunk(input: AhcfEncodeInput): Uint8Array {
  const graphemePool = input.graphemePool ?? [];
  const hasMedLodRaster = input.includeMedLodRaster ?? false;
  const hasGraphemePool = graphemePool.length > 0;

  let keyframeCount = 0;
  let deltaCount = 0;
  for (const item of input.frames) {
    if (item.kind === 'keyframe') keyframeCount++;
    else deltaCount++;
  }

  const indexTableOffset = AHCF_HEADER_SIZE;
  const streamStartOffset = indexTableOffset + keyframeCount * AHCF_KEYFRAME_ENTRY_SIZE;

  const streamWriter = new BinaryWriter(8192);
  const keyframeEntries: KeyframeIndexEntry[] = [];
  let deltasSeen = 0;

  for (const item of input.frames) {
    if (item.kind === 'keyframe') {
      const kf = item.frame;
      const cellCount = kf.cols * kf.rows;
      if (
        kf.codepoints.length !== cellCount ||
        kf.fgRgba.length !== cellCount ||
        kf.bgRgba.length !== cellCount ||
        kf.attrs.length !== cellCount
      ) {
        throw new Error('AHCF encode error: keyframe planar array length mismatch');
      }

      keyframeEntries.push({
        relTsMs: kf.relTsMs,
        payloadOffset: streamStartOffset + streamWriter.length,
        firstDeltaIdx: deltasSeen,
      });

      streamWriter.writeU8(AHCF_FRAME_KEYFRAME);
      streamWriter.writeU32(kf.relTsMs);
      streamWriter.writeU16(kf.cols);
      streamWriter.writeU16(kf.rows);
      streamWriter.writeU16(kf.cursor.col);
      streamWriter.writeU16(kf.cursor.row);
      streamWriter.writeU8(encodeCursorFlags(kf.cursor.visible, kf.cursor.style));
      streamWriter.writeU8(kf.altScreen ? MODE_FLAG_ALT_SCREEN : 0);

      encodeRleU32(streamWriter, kf.codepoints);
      encodeRleU32(streamWriter, kf.fgRgba);
      encodeRleU32(streamWriter, kf.bgRgba);
      encodeRleU8(streamWriter, kf.attrs);

      if (hasMedLodRaster) {
        const raster =
          kf.medLodRaster ??
          computeMedLodRaster({
            cols: kf.cols,
            rows: kf.rows,
            tsMs: input.baseTsMs + kf.relTsMs,
            cursor: kf.cursor,
            altScreen: kf.altScreen ?? false,
            codepoints: kf.codepoints,
            fgRgba: kf.fgRgba,
            bgRgba: kf.bgRgba,
            attrs: kf.attrs,
            graphemePool,
          });
        const expectedBlocks = Math.ceil(kf.cols / 2) * kf.rows;
        if (raster.coverage.length !== expectedBlocks || raster.rgb565.length !== expectedBlocks) {
          throw new Error('AHCF encode error: medLodRaster size mismatch');
        }
        const covBytes = Math.ceil(expectedBlocks / 2);
        const packedCov = new Uint8Array(covBytes);
        for (let i = 0; i < expectedBlocks; i++) {
          const cov = raster.coverage[i]! & 0x0f;
          if ((i & 1) === 0) {
            packedCov[i >>> 1] = (packedCov[i >>> 1]! & 0xf0) | cov;
          } else {
            packedCov[i >>> 1] = (packedCov[i >>> 1]! & 0x0f) | (cov << 4);
          }
        }
        streamWriter.writeBytes(packedCov);
        for (let i = 0; i < expectedBlocks; i++) {
          streamWriter.writeU16(raster.rgb565[i]!);
        }
      }
    } else {
      const df = item.frame;
      deltasSeen++;

      streamWriter.writeU8(AHCF_FRAME_DELTA);
      streamWriter.writeU32(df.relTsMs);
      streamWriter.writeU16(df.cursor.col);
      streamWriter.writeU16(df.cursor.row);
      streamWriter.writeU8(encodeCursorFlags(df.cursor.visible, df.cursor.style));
      streamWriter.writeU16(df.scrollUpLines ?? 0);
      streamWriter.writeU16(df.dirtyRows.length);

      for (const row of df.dirtyRows) {
        streamWriter.writeU16(row.rowIdx);
        streamWriter.writeU16(row.spans.length);
        for (const span of row.spans) {
          const len = span.codepoints.length;
          if (
            span.fgRgba.length !== len ||
            span.bgRgba.length !== len ||
            span.attrs.length !== len
          ) {
            throw new Error('AHCF encode error: dirty span planar array length mismatch');
          }
          streamWriter.writeU16(span.startCol);
          streamWriter.writeU16(len);
          encodeRleU32(streamWriter, span.codepoints);
          encodeRleU32(streamWriter, span.fgRgba);
          encodeRleU32(streamWriter, span.bgRgba);
          encodeRleU8(streamWriter, span.attrs);
        }
      }
    }
  }

  const streamBytes = streamWriter.toUint8Array();
  const graphemePoolOffset = hasGraphemePool ? streamStartOffset + streamBytes.byteLength : 0;

  const poolWriter = new BinaryWriter(256);
  if (hasGraphemePool) {
    const textEncoder = new TextEncoder();
    poolWriter.writeU32(graphemePool.length);
    for (const g of graphemePool) {
      const encoded = textEncoder.encode(g);
      poolWriter.writeU16(encoded.byteLength);
      poolWriter.writeBytes(encoded);
    }
  }
  const poolBytes = poolWriter.toUint8Array();

  const finalWriter = new BinaryWriter(
    streamStartOffset + streamBytes.byteLength + poolBytes.byteLength,
  );
  // Header (32 bytes)
  finalWriter.writeU8(AHCF_MAGIC[0]);
  finalWriter.writeU8(AHCF_MAGIC[1]);
  finalWriter.writeU8(AHCF_MAGIC[2]);
  finalWriter.writeU8(AHCF_MAGIC[3]);
  finalWriter.writeU16(AHCF_VERSION);
  const flags =
    (hasMedLodRaster ? AHCF_FLAG_HAS_MED_LOD_RASTER : 0) |
    (hasGraphemePool ? AHCF_FLAG_UTF8_GRAPHEME_POOL : 0);
  finalWriter.writeU16(flags);
  finalWriter.writeU64(input.baseTsMs);
  finalWriter.writeU32(keyframeCount);
  finalWriter.writeU32(deltaCount);
  finalWriter.writeU32(indexTableOffset);
  finalWriter.writeU32(graphemePoolOffset);

  // Keyframe Offset Table
  for (const entry of keyframeEntries) {
    finalWriter.writeU32(entry.relTsMs);
    finalWriter.writeU32(entry.payloadOffset);
    finalWriter.writeU32(entry.firstDeltaIdx);
  }

  finalWriter.writeBytes(streamBytes);
  if (hasGraphemePool) {
    finalWriter.writeBytes(poolBytes);
  }

  return finalWriter.toUint8Array();
}
