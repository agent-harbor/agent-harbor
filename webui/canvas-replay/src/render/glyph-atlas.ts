/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HiDPI monospace glyph atlas generator (`specs/Infinite-Canvas-Session-Replay.md`
 * §2 ICSR-AREQ5, §5.4):
 *   - Pre-rasterizes printable ASCII (normal, bold, italic, bold-italic),
 *     Latin-1 Supplement, Unicode Box Drawing, Block Elements, and common
 *     terminal symbols at 2× DPR (configurable)
 *   - Maintains an O(1) dynamic LRU page inside the atlas for arbitrary Unicode
 *     codepoints and multi-codepoint emoji / grapheme clusters
 *   - Tracks dirty glyph slots so WebGL2 only uploads changed atlas cells via
 *     `texSubImage2D`
 *   - Automatically falls back to a deterministic software bitmap rasterizer
 *     when DOM `Canvas` / `OffscreenCanvas` is unavailable (e.g. Node/Vitest).
 */

import { CELL_ATTR_BOLD, CELL_ATTR_ITALIC } from '../codec/ahcf';

export const DEFAULT_GLYPH_FONT_STACK =
  '"JetBrains Mono", "Geist Mono", "SpaceMono", "Fira Code", ui-monospace, monospace';

export type GlyphStyleMask = 0 | 1 | 2 | 3;

export const GLYPH_STYLE_NORMAL: GlyphStyleMask = 0;
export const GLYPH_STYLE_BOLD: GlyphStyleMask = 1;
export const GLYPH_STYLE_ITALIC: GlyphStyleMask = 2;
export const GLYPH_STYLE_BOLD_ITALIC: GlyphStyleMask = 3;

export interface GlyphAtlasOptions {
  /** Font family stack (default: JetBrains Mono / Geist Mono / SpaceMono). */
  fontFamily?: string;
  /** Logical CSS font size in px before DPR scaling (default: 14). */
  fontSizePx?: number;
  /** HiDPI rasterization scale factor (default: 2). */
  dpr?: number;
  /** Atlas texture width in device pixels (default: 2048). */
  atlasWidth?: number;
  /** Atlas texture height in device pixels (default: 2048). */
  atlasHeight?: number;
  /** Cell padding in device pixels to avoid bilinear bleed (default: 2). */
  cellPaddingPx?: number;
  /** Optional hard cap on dynamic LRU glyph slots (defaults to remaining atlas slots). */
  maxDynamicSlots?: number;
  /** Force software bitmap backend (useful for deterministic headless testing). */
  forceSoftwareBackend?: boolean;
}

export interface GlyphMetrics {
  readonly key: string;
  readonly grapheme: string;
  readonly style: GlyphStyleMask;
  readonly slotIndex: number;
  /** Pixel origin & dimensions in the atlas texture. */
  readonly px: number;
  readonly py: number;
  readonly pw: number;
  readonly ph: number;
  /** Normalized UV bounds in `[0, 1]` inset to glyph content. */
  readonly u0: number;
  readonly v0: number;
  readonly u1: number;
  readonly v1: number;
  /** Pinned pre-baked glyph (never evicted by LRU). */
  readonly pinned: boolean;
}

export interface DirtyAtlasRegion {
  readonly slotIndex: number;
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  /** Optional RGBA pixel slice when running on software backend. */
  readonly pixels?: Uint8Array;
}

export interface GlyphAtlasStats {
  readonly atlasWidth: number;
  readonly atlasHeight: number;
  readonly cellWidthPx: number;
  readonly cellHeightPx: number;
  readonly cols: number;
  readonly rows: number;
  readonly totalSlots: number;
  readonly pinnedCount: number;
  readonly dynamicCount: number;
  readonly dynamicCapacity: number;
  readonly hits: number;
  readonly misses: number;
  readonly evictions: number;
  readonly version: number;
  readonly backend: 'canvas2d' | 'software';
}

const TERMINAL_EXTRA_SYMBOLS: readonly string[] = [
  '✓',
  '✗',
  '✔',
  '✖',
  '•',
  '·',
  '→',
  '←',
  '↑',
  '↓',
  '↔',
  '…',
  '◆',
  '●',
  '○',
  '▸',
  '▾',
  '■',
  '□',
  '⚠',
  '⚡',
  '\uFFFD',
];

export function cellAttrsToGlyphStyle(attrs: number): GlyphStyleMask {
  const bold = (attrs & CELL_ATTR_BOLD) !== 0 ? GLYPH_STYLE_BOLD : 0;
  const italic = (attrs & CELL_ATTR_ITALIC) !== 0 ? GLYPH_STYLE_ITALIC : 0;
  return (bold | italic) as GlyphStyleMask;
}

function makeGlyphKey(grapheme: string, style: GlyphStyleMask): string {
  return `${style}:${grapheme}`;
}

type CanvasLike = HTMLCanvasElement | OffscreenCanvas;
type Context2DLike = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

function tryCreateAtlasCanvas(
  width: number,
  height: number,
): { canvas: CanvasLike; ctx: Context2DLike } | null {
  try {
    if (typeof OffscreenCanvas !== 'undefined') {
      const canvas = new OffscreenCanvas(width, height);
      const ctx = canvas.getContext('2d');
      if (ctx) return { canvas, ctx };
    }
  } catch {
    // Fall through to HTMLCanvasElement / software backend.
  }

  try {
    if (typeof document !== 'undefined' && typeof document.createElement === 'function') {
      const canvas = document.createElement('canvas');
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext('2d');
      if (ctx) return { canvas, ctx };
    }
  } catch {
    // Fall through to software backend.
  }

  return null;
}

/**
 * Deterministic software glyph rasterizer producing clean white RGBA bitmaps
 * (alpha channel carries crisp coverage so shader tinting works identically to
 * the Canvas2D backend). Used in headless Node/Vitest environments.
 */
function rasterizeSoftwareGlyph(
  buf: Uint8Array,
  atlasWidth: number,
  px: number,
  py: number,
  pw: number,
  ph: number,
  pad: number,
  grapheme: string,
  style: GlyphStyleMask,
): Uint8Array {
  const cellBytes = new Uint8Array(pw * ph * 4);
  if (grapheme === ' ' || grapheme === '\0' || grapheme.length === 0) {
    // Clear slot in full atlas buffer.
    for (let row = 0; row < ph; row++) {
      const dstOffset = ((py + row) * atlasWidth + px) * 4;
      buf.fill(0, dstOffset, dstOffset + pw * 4);
    }
    return cellBytes;
  }

  // Deterministic bit pattern seeded from codepoints + style so distinct glyphs produce distinct bitmaps.
  let hash = 2166136261 >>> 0;
  for (let i = 0; i < grapheme.length; i++) {
    hash = Math.imul(hash ^ grapheme.charCodeAt(i), 16777619) >>> 0;
  }
  hash = Math.imul(hash ^ (style + 17), 16777619) >>> 0;

  const isBold = (style & GLYPH_STYLE_BOLD) !== 0;
  const isItalic = (style & GLYPH_STYLE_ITALIC) !== 0;

  const innerW = Math.max(2, pw - pad * 2);
  const innerH = Math.max(2, ph - pad * 2);
  const cp = grapheme.codePointAt(0) ?? 0x3f;
  const isBlockOrBox = (cp >= 0x2500 && cp <= 0x259f) || cp === 0x2588;

  for (let y = 0; y < innerH; y++) {
    const ny = y / Math.max(1, innerH - 1);
    const slant = isItalic ? Math.round((0.5 - ny) * 2) : 0;
    const rowMask = Math.imul(hash ^ (y * 2654435761), 2246822519) >>> 0;

    for (let x = 0; x < innerW; x++) {
      const sx = x + slant;
      if (sx < 0 || sx >= innerW) continue;

      let lit = false;
      if (isBlockOrBox) {
        // Fill crisp box/block geometry for box-drawing & block elements.
        const midX = Math.floor(innerW / 2);
        const midY = Math.floor(innerH / 2);
        lit =
          cp >= 0x2580
            ? y >= (cp === 0x2584 ? midY : 0) && y < (cp === 0x2580 ? midY : innerH)
            : Math.abs(sx - midX) <= 1 || Math.abs(y - midY) <= 1;
      } else {
        const bit = (rowMask >>> sx % 24) & 1;
        const onFrame =
          sx === 1 || sx === innerW - 2 || y === 1 || y === innerH - 2 || (isBold && sx === 2);
        lit = bit === 1 || (onFrame && ((hash >>> y % 16) & 1) === 1);
      }

      if (lit) {
        const ax = pad + x;
        const ay = pad + y;
        const localIdx = (ay * pw + ax) * 4;
        const alpha = isBold ? 255 : 230;
        cellBytes[localIdx] = 255;
        cellBytes[localIdx + 1] = 255;
        cellBytes[localIdx + 2] = 255;
        cellBytes[localIdx + 3] = alpha;
      }
    }
  }

  // Copy cell into full atlas buffer.
  for (let row = 0; row < ph; row++) {
    const srcStart = row * pw * 4;
    const dstStart = ((py + row) * atlasWidth + px) * 4;
    buf.set(cellBytes.subarray(srcStart, srcStart + pw * 4), dstStart);
  }

  return cellBytes;
}

export class GlyphAtlas {
  readonly fontFamily: string;
  readonly fontSizePx: number;
  readonly dpr: number;
  readonly atlasWidth: number;
  readonly atlasHeight: number;
  readonly cellPaddingPx: number;
  readonly cellWidthPx: number;
  readonly cellHeightPx: number;
  readonly cols: number;
  readonly rows: number;
  readonly totalSlots: number;
  readonly backend: 'canvas2d' | 'software';

  private readonly canvas: CanvasLike | null;
  private readonly ctx: Context2DLike | null;
  private readonly pixelBuffer: Uint8Array | null;

  private readonly pinnedGlyphs = new Map<string, GlyphMetrics>();
  /** Fast lookup for ASCII codepoints `0x20..0x7E` across all 4 style masks. */
  private readonly asciiFastCache: Array<GlyphMetrics | undefined> = new Array(128 * 4);
  /** Insertion-ordered Map acting as O(1) LRU cache (oldest entry first). */
  private readonly dynamicGlyphs = new Map<string, GlyphMetrics>();
  private readonly freeDynamicSlots: number[] = [];
  private readonly dynamicCapacity: number;

  private readonly dirtyRegions = new Map<number, DirtyAtlasRegion>();
  private fullUploadPending = true;

  private nextPinnedSlot = 0;
  private hits = 0;
  private misses = 0;
  private evictions = 0;
  private version = 1;

  constructor(options: GlyphAtlasOptions = {}) {
    this.fontFamily = options.fontFamily ?? DEFAULT_GLYPH_FONT_STACK;
    this.fontSizePx = Math.max(8, options.fontSizePx ?? 14);
    this.dpr = Math.max(1, options.dpr ?? 2);
    this.atlasWidth = Math.max(256, options.atlasWidth ?? 2048);
    this.atlasHeight = Math.max(256, options.atlasHeight ?? 2048);
    this.cellPaddingPx = Math.max(1, options.cellPaddingPx ?? 2);

    const surface = options.forceSoftwareBackend
      ? null
      : tryCreateAtlasCanvas(this.atlasWidth, this.atlasHeight);

    if (surface) {
      this.canvas = surface.canvas;
      this.ctx = surface.ctx;
      this.pixelBuffer = null;
      this.backend = 'canvas2d';
    } else {
      this.canvas = null;
      this.ctx = null;
      this.pixelBuffer = new Uint8Array(this.atlasWidth * this.atlasHeight * 4);
      this.backend = 'software';
    }

    const scaledFont = this.fontSizePx * this.dpr;
    let measuredAdvance = Math.ceil(scaledFont * 0.62);
    if (this.ctx) {
      this.ctx.font = `400 ${scaledFont}px ${this.fontFamily}`;
      const metrics = this.ctx.measureText('M');
      if (Number.isFinite(metrics.width) && metrics.width > 0) {
        measuredAdvance = Math.ceil(metrics.width);
      }
    }

    this.cellWidthPx = measuredAdvance + this.cellPaddingPx * 2;
    this.cellHeightPx = Math.ceil(scaledFont * 1.32) + this.cellPaddingPx * 2;
    this.cols = Math.max(1, Math.floor(this.atlasWidth / this.cellWidthPx));
    this.rows = Math.max(1, Math.floor(this.atlasHeight / this.cellHeightPx));
    this.totalSlots = this.cols * this.rows;

    // Pre-bake standard terminal glyph pages (pinned, never evicted).
    this.bakeInitialPages();

    const remainingSlots = Math.max(1, this.totalSlots - this.nextPinnedSlot);
    this.dynamicCapacity =
      options.maxDynamicSlots !== undefined
        ? Math.max(1, Math.min(remainingSlots, options.maxDynamicSlots))
        : remainingSlots;

    for (let s = this.nextPinnedSlot + this.dynamicCapacity - 1; s >= this.nextPinnedSlot; s--) {
      this.freeDynamicSlots.push(s);
    }
  }

  /**
   * Look up (or dynamically rasterize into the LRU page) a glyph for
   * `(grapheme, style)`.
   */
  getGlyph(grapheme: string, style: GlyphStyleMask = GLYPH_STYLE_NORMAL): GlyphMetrics {
    const ch = grapheme.length > 0 ? grapheme : ' ';
    if (ch.length === 1) {
      const cp = ch.charCodeAt(0);
      if (cp < 128) {
        const fast = this.asciiFastCache[cp * 4 + style];
        if (fast) {
          this.hits++;
          return fast;
        }
      }
    }

    const key = makeGlyphKey(ch, style);
    const pinned = this.pinnedGlyphs.get(key);
    if (pinned) {
      this.hits++;
      return pinned;
    }

    const existing = this.dynamicGlyphs.get(key);
    if (existing) {
      // Promote to most-recently-used position in Map insertion order.
      this.dynamicGlyphs.delete(key);
      this.dynamicGlyphs.set(key, existing);
      this.hits++;
      return existing;
    }

    this.misses++;
    let slotIndex: number;
    if (this.freeDynamicSlots.length > 0) {
      slotIndex = this.freeDynamicSlots.pop()!;
    } else {
      // Evict least-recently-used dynamic entry (first key in Map).
      const oldest = this.dynamicGlyphs.entries().next().value;
      if (!oldest) {
        // Pathological 0-capacity fallback: return replacement glyph.
        return this.pinnedGlyphs.get(makeGlyphKey('\uFFFD', GLYPH_STYLE_NORMAL))!;
      }
      const [oldestKey, oldestMetrics] = oldest;
      this.dynamicGlyphs.delete(oldestKey);
      slotIndex = oldestMetrics.slotIndex;
      this.evictions++;
    }

    const metrics = this.rasterizeIntoSlot(ch, style, slotIndex, false);
    this.dynamicGlyphs.set(key, metrics);
    this.version++;
    return metrics;
  }

  /**
   * Fast-path lookup for a single Unicode codepoint avoiding string allocations
   * for cached ASCII characters.
   */
  getCodepointGlyph(codepoint: number, style: GlyphStyleMask = GLYPH_STYLE_NORMAL): GlyphMetrics {
    if (codepoint >= 0x20 && codepoint < 0x7f) {
      const fast = this.asciiFastCache[codepoint * 4 + style];
      if (fast) {
        this.hits++;
        return fast;
      }
    }
    const ch = codepoint === 0 ? ' ' : String.fromCodePoint(codepoint);
    return this.getGlyph(ch, style);
  }

  hasGlyph(grapheme: string, style: GlyphStyleMask = GLYPH_STYLE_NORMAL): boolean {
    const key = makeGlyphKey(grapheme, style);
    return this.pinnedGlyphs.has(key) || this.dynamicGlyphs.has(key);
  }

  needsFullUpload(): boolean {
    return this.fullUploadPending;
  }

  markFullUploaded(): void {
    this.fullUploadPending = false;
    this.dirtyRegions.clear();
  }

  /**
   * Consume pending dirty glyph slot regions since the previous upload so
   * WebGL2 can issue minimal `texSubImage2D` updates.
   */
  consumeDirtyRegions(): DirtyAtlasRegion[] {
    if (this.dirtyRegions.size === 0) return [];
    const list = Array.from(this.dirtyRegions.values());
    this.dirtyRegions.clear();
    return list;
  }

  getCanvasSource(): HTMLCanvasElement | OffscreenCanvas | null {
    return this.canvas;
  }

  getPixelBuffer(): Uint8Array | null {
    return this.pixelBuffer;
  }

  getStats(): GlyphAtlasStats {
    return {
      atlasWidth: this.atlasWidth,
      atlasHeight: this.atlasHeight,
      cellWidthPx: this.cellWidthPx,
      cellHeightPx: this.cellHeightPx,
      cols: this.cols,
      rows: this.rows,
      totalSlots: this.totalSlots,
      pinnedCount: this.pinnedGlyphs.size,
      dynamicCount: this.dynamicGlyphs.size,
      dynamicCapacity: this.dynamicCapacity,
      hits: this.hits,
      misses: this.misses,
      evictions: this.evictions,
      version: this.version,
      backend: this.backend,
    };
  }

  dispose(): void {
    this.pinnedGlyphs.clear();
    this.dynamicGlyphs.clear();
    this.dirtyRegions.clear();
    this.asciiFastCache.fill(undefined);
  }

  private bakeInitialPages(): void {
    // Ensure at least 16 slots remain for dynamic LRU even on tiny custom test atlases.
    const maxPinned = Math.max(1, this.totalSlots - 16);

    const bake = (ch: string, style: GlyphStyleMask): boolean => {
      if (this.nextPinnedSlot >= maxPinned) return false;
      const key = makeGlyphKey(ch, style);
      if (this.pinnedGlyphs.has(key)) return true;
      const slot = this.nextPinnedSlot++;
      const metrics = this.rasterizeIntoSlot(ch, style, slot, true);
      this.pinnedGlyphs.set(key, metrics);
      if (ch.length === 1) {
        const cp = ch.charCodeAt(0);
        if (cp < 128) {
          this.asciiFastCache[cp * 4 + style] = metrics;
        }
      }
      return true;
    };

    // 1. Printable ASCII (normal first so even small test atlases always have ASCII).
    for (let cp = 0x20; cp <= 0x7e; cp++) {
      if (!bake(String.fromCharCode(cp), GLYPH_STYLE_NORMAL)) return;
    }

    // 2. Replacement character & common terminal symbols.
    for (const sym of TERMINAL_EXTRA_SYMBOLS) {
      if (!bake(sym, GLYPH_STYLE_NORMAL)) return;
    }

    // 3. Printable ASCII bold, italic, bold-italic.
    for (const style of [GLYPH_STYLE_BOLD, GLYPH_STYLE_ITALIC, GLYPH_STYLE_BOLD_ITALIC] as const) {
      for (let cp = 0x20; cp <= 0x7e; cp++) {
        if (!bake(String.fromCharCode(cp), style)) return;
      }
    }

    // 4. Box Drawing (U+2500..U+257F) and Block Elements (U+2580..U+259F).
    for (let cp = 0x2500; cp <= 0x259f; cp++) {
      if (!bake(String.fromCodePoint(cp), GLYPH_STYLE_NORMAL)) return;
    }

    // 5. Latin-1 Supplement (U+00A0..U+00FF).
    for (let cp = 0x00a0; cp <= 0x00ff; cp++) {
      if (!bake(String.fromCodePoint(cp), GLYPH_STYLE_NORMAL)) return;
    }
  }

  private rasterizeIntoSlot(
    grapheme: string,
    style: GlyphStyleMask,
    slotIndex: number,
    pinned: boolean,
  ): GlyphMetrics {
    const col = slotIndex % this.cols;
    const row = Math.floor(slotIndex / this.cols);
    const px = col * this.cellWidthPx;
    const py = row * this.cellHeightPx;
    const pw = this.cellWidthPx;
    const ph = this.cellHeightPx;
    const pad = this.cellPaddingPx;

    let softwareSlice: Uint8Array | undefined;

    if (this.ctx) {
      const ctx = this.ctx;
      ctx.clearRect(px, py, pw, ph);
      if (grapheme !== ' ' && grapheme !== '\0') {
        const isBold = (style & GLYPH_STYLE_BOLD) !== 0;
        const isItalic = (style & GLYPH_STYLE_ITALIC) !== 0;
        const scaledFont = this.fontSizePx * this.dpr;
        ctx.font = `${isItalic ? 'italic ' : ''}${isBold ? '700 ' : '400 '}${scaledFont}px ${this.fontFamily}`;
        ctx.fillStyle = '#FFFFFF';
        ctx.textAlign = 'left';
        ctx.textBaseline = 'top';
        ctx.fillText(grapheme, px + pad, py + pad, pw - pad * 2);
      }
    } else if (this.pixelBuffer) {
      softwareSlice = rasterizeSoftwareGlyph(
        this.pixelBuffer,
        this.atlasWidth,
        px,
        py,
        pw,
        ph,
        pad,
        grapheme,
        style,
      );
    }

    if (!this.fullUploadPending) {
      this.dirtyRegions.set(slotIndex, {
        slotIndex,
        x: px,
        y: py,
        width: pw,
        height: ph,
        ...(softwareSlice ? { pixels: softwareSlice } : {}),
      });
    }

    // Inset UV slightly by cellPaddingPx so glyph quads sample strictly inside cell bounds.
    const u0 = (px + pad * 0.5) / this.atlasWidth;
    const v0 = (py + pad * 0.5) / this.atlasHeight;
    const u1 = (px + pw - pad * 0.5) / this.atlasWidth;
    const v1 = (py + ph - pad * 0.5) / this.atlasHeight;

    return {
      key: makeGlyphKey(grapheme, style),
      grapheme,
      style,
      slotIndex,
      px,
      py,
      pw,
      ph,
      u0,
      v0,
      u1,
      v1,
      pinned,
    };
  }
}
