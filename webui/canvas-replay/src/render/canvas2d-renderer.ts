/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Clean initial Canvas2D renderer implementing the 3-tier LOD visual pipeline
 * (Far heat-tiles, Medium mini-terminal syntax rasters + semantic status rims,
 * Close crisp monospace cell grid + header chrome) and a common `SceneRenderer`
 * interface so M2's WebGL2 instanced renderer plugs in seamlessly.
 */

import {
  AHCF_GRAPHEME_INDEX_MASK,
  AHCF_GRAPHEME_POOL_BIT,
  CELL_ATTR_BOLD,
  CELL_ATTR_CONTINUATION,
  CELL_ATTR_DIM,
  CELL_ATTR_INVERSE,
  CELL_ATTR_ITALIC,
  CELL_ATTR_UNDERLINE,
  rgb565ToRgb,
  unpackRgba,
  type MedLodRaster,
  type TerminalCellGrid,
} from '../codec/ahcf';
import type { SessionEntry } from '../codec/manifest';
import type { ThroughputSample } from '../codec/throughput';
import { PANE_HEADER_HEIGHT, type CameraPose, type WorldRect } from '../engine/camera';
import type { SessionLifecycleState } from '../engine/lifecycle';
import { resolveStatusRimColor, type LodTier } from './lod';

export interface RenderPaneItem {
  readonly session: SessionEntry;
  readonly rect: WorldRect;
  readonly lifecycle: SessionLifecycleState;
  readonly lod: LodTier;
  readonly projectedWidthPx: number;
  readonly throughput: ThroughputSample;
  readonly medLodRaster?: MedLodRaster | null;
  readonly cellGrid?: TerminalCellGrid | null;
}

export interface SceneRenderFrame {
  readonly frameIdx: number;
  readonly globalTimeMs: number;
  readonly videoTimeS: number;
  readonly camera: CameraPose;
  readonly viewportWidth: number;
  readonly viewportHeight: number;
  readonly dpr: number;
  readonly visiblePanes: readonly RenderPaneItem[];
  readonly activePaneCount: number;
  readonly totalPaneCount: number;
}

export interface SceneRenderer {
  resize(width: number, height: number, dpr: number): void;
  render(frame: SceneRenderFrame): void;
  dispose(): void;
}

export interface Canvas2DRendererTheme {
  backdropBg: string;
  dotGridColor: string;
  paneBg: string;
  paneHeaderBg: string;
  defaultFg: string;
  fontFamily: string;
}

export const DEFAULT_CANVAS_THEME: Canvas2DRendererTheme = {
  backdropBg: '#090D16',
  dotGridColor: 'rgba(148, 163, 184, 0.16)',
  paneBg: '#0F172A',
  paneHeaderBg: '#1E293B',
  defaultFg: '#E2E8F0',
  fontFamily: '"JetBrains Mono", "Geist Mono", "Fira Code", ui-monospace, monospace',
};

function rgbaToCss(rgba: number, fallback: string): string {
  const [r, g, b, a] = unpackRgba(rgba);
  if (a === 0) return fallback;
  if (a === 255) return `rgb(${r},${g},${b})`;
  return `rgba(${r},${g},${b},${(a / 255).toFixed(3)})`;
}

function drawRoundedRectPath(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  radius: number,
): void {
  const r = Math.min(radius, w / 2, h / 2);
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.lineTo(x + w - r, y);
  ctx.quadraticCurveTo(x + w, y, x + w, y + r);
  ctx.lineTo(x + w, y + h - r);
  ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h);
  ctx.lineTo(x + r, y + h);
  ctx.quadraticCurveTo(x, y + h, x, y + h - r);
  ctx.lineTo(x, y + r);
  ctx.quadraticCurveTo(x, y, x + r, y);
  ctx.closePath();
}

export class Canvas2DRenderer implements SceneRenderer {
  private readonly ctx: CanvasRenderingContext2D;
  private readonly canvas: HTMLCanvasElement | null;
  private readonly theme: Canvas2DRendererTheme;
  private width = 1280;
  private height = 720;
  private dpr = 1;

  constructor(
    target: HTMLCanvasElement | CanvasRenderingContext2D,
    theme: Partial<Canvas2DRendererTheme> = {},
  ) {
    this.theme = { ...DEFAULT_CANVAS_THEME, ...theme };
    if ('getContext' in target && typeof target.getContext === 'function') {
      const ctx = target.getContext('2d');
      if (!ctx) {
        throw new Error('Failed to acquire CanvasRenderingContext2D');
      }
      this.canvas = target;
      this.ctx = ctx;
      this.width = target.width || 1280;
      this.height = target.height || 720;
    } else {
      this.canvas = null;
      this.ctx = target as CanvasRenderingContext2D;
    }
  }

  resize(width: number, height: number, dpr: number): void {
    this.width = Math.max(1, Math.floor(width));
    this.height = Math.max(1, Math.floor(height));
    this.dpr = Math.max(0.5, dpr);
    if (this.canvas) {
      this.canvas.width = Math.floor(this.width * this.dpr);
      this.canvas.height = Math.floor(this.height * this.dpr);
    }
  }

  render(frame: SceneRenderFrame): void {
    const ctx = this.ctx;
    const { viewportWidth, viewportHeight, dpr, camera } = frame;

    ctx.save();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    // 1. Backdrop fill
    ctx.fillStyle = this.theme.backdropBg;
    ctx.fillRect(0, 0, viewportWidth, viewportHeight);

    // 2. Subtle world-space dot grid (zoom-attenuated)
    this.drawBackdropGrid(ctx, camera, viewportWidth, viewportHeight);

    // 3. Apply camera world-to-screen transform
    ctx.translate(viewportWidth / 2, viewportHeight / 2);
    ctx.scale(camera.zoom, camera.zoom);
    ctx.translate(-camera.cx, -camera.cy);

    // 4. Draw visible panes according to LOD tier & deterministic lifecycle transform
    for (const item of frame.visiblePanes) {
      if (!item.lifecycle.visible || item.lifecycle.opacity <= 0.001) continue;
      this.drawPane(ctx, item, frame.videoTimeS, camera.zoom);
    }

    ctx.restore();
  }

  dispose(): void {
    // No external GPU resources to free in Canvas2D mode.
  }

  private drawBackdropGrid(
    ctx: CanvasRenderingContext2D,
    camera: CameraPose,
    viewportWidth: number,
    viewportHeight: number,
  ): void {
    // Choose a power-of-two spacing so dots remain visually calm across [0.05, 4.0].
    let worldStep = 64;
    while (worldStep * camera.zoom < 24) worldStep *= 2;
    while (worldStep * camera.zoom > 128) worldStep /= 2;

    const halfW = viewportWidth / (2 * camera.zoom);
    const halfH = viewportHeight / (2 * camera.zoom);
    const startX = Math.floor((camera.cx - halfW) / worldStep) * worldStep;
    const endX = Math.ceil((camera.cx + halfW) / worldStep) * worldStep;
    const startY = Math.floor((camera.cy - halfH) / worldStep) * worldStep;
    const endY = Math.ceil((camera.cy + halfH) / worldStep) * worldStep;

    ctx.fillStyle = this.theme.dotGridColor;
    for (let wy = startY; wy <= endY; wy += worldStep) {
      const sy = (wy - camera.cy) * camera.zoom + viewportHeight / 2;
      for (let wx = startX; wx <= endX; wx += worldStep) {
        const sx = (wx - camera.cx) * camera.zoom + viewportWidth / 2;
        ctx.fillRect(sx - 1, sy - 1, 2, 2);
      }
    }
  }

  private drawPane(
    ctx: CanvasRenderingContext2D,
    item: RenderPaneItem,
    videoTimeS: number,
    zoom: number,
  ): void {
    const { rect, lifecycle, lod } = item;
    const centerX = rect.x + rect.width / 2;
    const centerY = rect.y + rect.height / 2;

    ctx.save();
    ctx.globalAlpha = lifecycle.opacity;
    if (lifecycle.scale !== 1) {
      ctx.translate(centerX, centerY);
      ctx.scale(lifecycle.scale, lifecycle.scale);
      ctx.translate(-centerX, -centerY);
    }

    const rimColor = resolveStatusRimColor(lifecycle.status, lifecycle.antiHaltingRecoveryProgress);

    if (lod === 'far') {
      this.drawFarPane(ctx, item, rimColor, videoTimeS, zoom);
    } else if (lod === 'medium') {
      this.drawMediumPane(ctx, item, rimColor, videoTimeS, zoom);
    } else {
      this.drawClosePane(ctx, item, rimColor, videoTimeS, zoom);
    }

    ctx.restore();
  }

  private drawFarPane(
    ctx: CanvasRenderingContext2D,
    item: RenderPaneItem,
    rimColor: string,
    videoTimeS: number,
    zoom: number,
  ): void {
    const { rect, throughput } = item;
    const pulse = 0.85 + 0.15 * Math.sin(videoTimeS * (2 + throughput.normalizedHeat * 6));
    const heat = throughput.normalizedHeat * pulse;

    drawRoundedRectPath(ctx, rect.x, rect.y, rect.width, rect.height, 16);
    ctx.fillStyle = this.theme.paneBg;
    ctx.fill();

    // Inner throughput glow
    ctx.save();
    ctx.globalAlpha *= 0.18 + heat * 0.65;
    ctx.fillStyle = rimColor;
    ctx.fill();
    ctx.restore();

    ctx.strokeStyle = rimColor;
    ctx.lineWidth = Math.max(2, 2.5 / zoom);
    ctx.stroke();
  }

  private drawMediumPane(
    ctx: CanvasRenderingContext2D,
    item: RenderPaneItem,
    rimColor: string,
    videoTimeS: number,
    zoom: number,
  ): void {
    const { rect, session, medLodRaster, throughput } = item;
    drawRoundedRectPath(ctx, rect.x, rect.y, rect.width, rect.height, 8);
    ctx.fillStyle = this.theme.paneBg;
    ctx.fill();

    // Compact header bar
    ctx.fillStyle = this.theme.paneHeaderBg;
    ctx.fillRect(rect.x, rect.y, rect.width, PANE_HEADER_HEIGHT);

    // Subtle live activity pulse strip on header right
    const pulseAlpha =
      0.35 + 0.5 * throughput.normalizedHeat * (0.5 + 0.5 * Math.sin(videoTimeS * 5));
    ctx.save();
    ctx.globalAlpha *= pulseAlpha;
    ctx.fillStyle = rimColor;
    ctx.fillRect(rect.x + rect.width - 64, rect.y + 8, 52, 12);
    ctx.restore();

    // Mini-terminal line-bar syntax raster
    if (medLodRaster && medLodRaster.cols > 0 && medLodRaster.rows > 0) {
      const pad = 8;
      const bodyX = rect.x + pad;
      const bodyY = rect.y + PANE_HEADER_HEIGHT + pad;
      const bodyW = rect.width - pad * 2;
      const bodyH = rect.height - PANE_HEADER_HEIGHT - pad * 2;
      const cellW = bodyW / medLodRaster.cols;
      const cellH = bodyH / medLodRaster.rows;

      for (let r = 0; r < medLodRaster.rows; r++) {
        const rowBase = r * medLodRaster.cols;
        const barY = bodyY + r * cellH + cellH * 0.2;
        const barH = Math.max(1.5, cellH * 0.6);
        for (let c = 0; c < medLodRaster.cols; c++) {
          const cov = medLodRaster.coverage[rowBase + c]!;
          if (cov === 0) continue;
          const [red, grn, blu] = rgb565ToRgb(medLodRaster.rgb565[rowBase + c]!);
          ctx.fillStyle = `rgba(${red},${grn},${blu},${(0.35 + (cov / 15) * 0.65).toFixed(2)})`;
          ctx.fillRect(bodyX + c * cellW, barY, Math.max(1, cellW * 0.92), barH);
        }
      }
    }

    // Compact header label
    ctx.fillStyle = '#CBD5E1';
    ctx.font = `600 13px ${this.theme.fontFamily}`;
    ctx.textBaseline = 'middle';
    ctx.fillText(
      `${session.session_id} · ${session.role}`,
      rect.x + 10,
      rect.y + PANE_HEADER_HEIGHT / 2,
      rect.width - 84,
    );

    // 3 px semantic status rim
    drawRoundedRectPath(ctx, rect.x, rect.y, rect.width, rect.height, 8);
    ctx.strokeStyle = rimColor;
    ctx.lineWidth = Math.max(2, 3 / zoom);
    ctx.stroke();
  }

  private drawClosePane(
    ctx: CanvasRenderingContext2D,
    item: RenderPaneItem,
    rimColor: string,
    videoTimeS: number,
    zoom: number,
  ): void {
    const { rect, session, cellGrid, lifecycle } = item;

    drawRoundedRectPath(ctx, rect.x, rect.y, rect.width, rect.height, 8);
    ctx.fillStyle = this.theme.paneBg;
    ctx.fill();

    // Header chrome
    ctx.fillStyle = this.theme.paneHeaderBg;
    ctx.fillRect(rect.x, rect.y, rect.width, PANE_HEADER_HEIGHT);

    // Status dot
    ctx.fillStyle = rimColor;
    ctx.beginPath();
    ctx.arc(rect.x + 14, rect.y + PANE_HEADER_HEIGHT / 2, 5, 0, Math.PI * 2);
    ctx.fill();

    ctx.fillStyle = '#F1F5F9';
    ctx.font = `600 12px ${this.theme.fontFamily}`;
    ctx.textBaseline = 'middle';
    const headerText = `${session.session_id} · ${session.host} · ${session.role} · ${session.milestone} [${lifecycle.status}]`;
    ctx.fillText(headerText, rect.x + 26, rect.y + PANE_HEADER_HEIGHT / 2, rect.width - 36);

    // Terminal cell grid
    if (cellGrid && cellGrid.cols > 0 && cellGrid.rows > 0) {
      const pad = 6;
      const bodyX = rect.x + pad;
      const bodyY = rect.y + PANE_HEADER_HEIGHT + pad;
      const bodyW = rect.width - pad * 2;
      const bodyH = rect.height - PANE_HEADER_HEIGHT - pad * 2;
      const cellW = bodyW / cellGrid.cols;
      const cellH = bodyH / cellGrid.rows;
      const fontSize = Math.max(6, Math.floor(cellH * 0.82));

      ctx.textBaseline = 'top';
      for (let r = 0; r < cellGrid.rows; r++) {
        const rowBase = r * cellGrid.cols;
        const py = bodyY + r * cellH;
        for (let c = 0; c < cellGrid.cols; c++) {
          const idx = rowBase + c;
          const attrs = cellGrid.attrs[idx]!;
          if ((attrs & CELL_ATTR_CONTINUATION) !== 0) continue;

          const px = bodyX + c * cellW;
          const isInverse = (attrs & CELL_ATTR_INVERSE) !== 0;
          const fgRaw = isInverse ? cellGrid.bgRgba[idx]! : cellGrid.fgRgba[idx]!;
          const bgRaw = isInverse ? cellGrid.fgRgba[idx]! : cellGrid.bgRgba[idx]!;

          if (bgRaw >>> 24 !== 0 || isInverse) {
            ctx.fillStyle = rgbaToCss(bgRaw, this.theme.defaultFg);
            ctx.fillRect(px, py, cellW + 0.5, cellH + 0.5);
          }

          const cp = cellGrid.codepoints[idx]!;
          if (cp === 0 || cp === 0x20) continue;

          const glyph =
            (cp & AHCF_GRAPHEME_POOL_BIT) !== 0
              ? (cellGrid.graphemePool[cp & AHCF_GRAPHEME_INDEX_MASK] ?? '\uFFFD')
              : String.fromCodePoint(cp);

          const isBold = (attrs & CELL_ATTR_BOLD) !== 0;
          const isItalic = (attrs & CELL_ATTR_ITALIC) !== 0;
          const isDim = (attrs & CELL_ATTR_DIM) !== 0;
          const isUnderline = (attrs & CELL_ATTR_UNDERLINE) !== 0;

          ctx.font = `${isItalic ? 'italic ' : ''}${isBold ? '700 ' : '400 '}${fontSize}px ${this.theme.fontFamily}`;
          ctx.fillStyle = rgbaToCss(fgRaw, this.theme.defaultFg);
          if (isDim) {
            ctx.save();
            ctx.globalAlpha *= 0.6;
            ctx.fillText(glyph, px, py + 1);
            ctx.restore();
          } else {
            ctx.fillText(glyph, px, py + 1);
          }

          if (isUnderline) {
            ctx.fillRect(px, py + cellH - 1.5, cellW, 1);
          }
        }
      }

      // Deterministic cursor blink (driven purely by videoTimeS, never wall clock!)
      if (cellGrid.cursor.visible && lifecycle.phase === 'active') {
        const blinkOn = Math.floor(videoTimeS * 2) % 2 === 0;
        if (blinkOn) {
          const cx = bodyX + cellGrid.cursor.col * cellW;
          const cy = bodyY + cellGrid.cursor.row * cellH;
          ctx.fillStyle = 'rgba(226, 232, 240, 0.78)';
          if (cellGrid.cursor.style === 'beam') {
            ctx.fillRect(cx, cy, Math.max(1.5, cellW * 0.2), cellH);
          } else if (cellGrid.cursor.style === 'underline') {
            ctx.fillRect(cx, cy + cellH - 2, cellW, 2);
          } else {
            ctx.fillRect(cx, cy, cellW, cellH);
          }
        }
      }
    }

    // Pane border rim
    drawRoundedRectPath(ctx, rect.x, rect.y, rect.width, rect.height, 8);
    ctx.strokeStyle = rimColor;
    ctx.lineWidth = Math.max(1.5, 2.5 / zoom);
    ctx.stroke();
  }
}
