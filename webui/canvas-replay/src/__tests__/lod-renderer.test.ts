/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M2 Multi-LOD Renderer & HiDPI Glyph Atlas verification (`ICSR-AREQ4`,
 * `ICSR-AREQ5`, §5.4):
 *   - ±8% LOD hysteresis around 60 px and 240 px boundaries
 *   - Semantic status rim color & RGBA shader mappings (including
 *     crimson→emerald anti-halting recovery interpolation)
 *   - HiDPI monospace GlyphAtlas pre-baking, UV bounds, dynamic LRU caching &
 *     eviction, pinned page preservation, and dirty-region incremental uploads
 *   - WebGL2Renderer 4-pass instanced pipeline (shader compile/link, VAO/VBO
 *     divisor setup, incremental Medium-LOD raster atlas uploads, Far/Medium/
 *     Close draw calls, flush/dispose lifecycle)
 *   - Clean automatic Canvas2DRenderer fallback when WebGL2 is unavailable
 */

import { describe, expect, it, vi } from 'vitest';

import {
  CELL_ATTR_BOLD,
  CELL_ATTR_DIM,
  CELL_ATTR_INVERSE,
  CELL_ATTR_ITALIC,
  CELL_ATTR_UNDERLINE,
  computeMedLodRaster,
  createTerminalCellGrid,
  packRgba,
} from '../codec/ahcf';
import { ChunkLoader } from '../data/chunk-loader';
import { Camera2D } from '../engine/camera';
import { CanvasReplayScene } from '../engine/scene';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import { computeHierarchyTreeLayout, computeMilestoneClusterLayout } from '../layout/index';
import {
  Canvas2DRenderer,
  type RenderPaneItem,
  type SceneRenderFrame,
} from '../render/canvas2d-renderer';
import {
  GLYPH_STYLE_BOLD,
  GLYPH_STYLE_BOLD_ITALIC,
  GLYPH_STYLE_ITALIC,
  GLYPH_STYLE_NORMAL,
  GlyphAtlas,
  cellAttrsToGlyphStyle,
} from '../render/glyph-atlas';
import {
  LOD_CLOSE_TO_MEDIUM_PX,
  LOD_FAR_TO_MEDIUM_PX,
  LOD_MEDIUM_TO_CLOSE_PX,
  LOD_MEDIUM_TO_FAR_PX,
  STATUS_RIM_COLORS,
  parseHexColorRgba,
  resolveStatusRimColor,
  resolveStatusRimRgba,
  selectLodTier,
} from '../render/lod';
import { WEBGL2_SHADERS, WebGL2Renderer, createSceneRenderer } from '../render/webgl2-renderer';

interface MockWebGL2Recorder {
  gl: WebGL2RenderingContext;
  shadersCompiled: number;
  programsLinked: number;
  vaosCreated: number;
  buffersCreated: number;
  texturesCreated: number;
  texSubImageCalls: number;
  drawArraysCalls: number;
  drawArraysInstancedCalls: Array<{
    mode: number;
    first: number;
    count: number;
    instances: number;
  }>;
  divisorsSet: Array<{ index: number; divisor: number }>;
  finishCalls: number;
  deletedPrograms: number;
  deletedBuffers: number;
  deletedVaos: number;
  deletedTextures: number;
}

function createMockWebGL2Context(options: { failCompile?: boolean } = {}): MockWebGL2Recorder {
  let nextId = 1;
  const recorder: MockWebGL2Recorder = {
    gl: null as unknown as WebGL2RenderingContext,
    shadersCompiled: 0,
    programsLinked: 0,
    vaosCreated: 0,
    buffersCreated: 0,
    texturesCreated: 0,
    texSubImageCalls: 0,
    drawArraysCalls: 0,
    drawArraysInstancedCalls: [],
    divisorsSet: [],
    finishCalls: 0,
    deletedPrograms: 0,
    deletedBuffers: 0,
    deletedVaos: 0,
    deletedTextures: 0,
  };

  const noop = vi.fn();

  const gl = {
    VERTEX_SHADER: 0x8b31,
    FRAGMENT_SHADER: 0x8b30,
    COMPILE_STATUS: 0x8b81,
    LINK_STATUS: 0x8b82,
    ARRAY_BUFFER: 0x8892,
    STATIC_DRAW: 0x88e4,
    DYNAMIC_DRAW: 0x88e8,
    FLOAT: 0x1406,
    TRIANGLES: 0x0004,
    TEXTURE_2D: 0x0de1,
    TEXTURE0: 0x84c0,
    TEXTURE_MIN_FILTER: 0x2801,
    TEXTURE_MAG_FILTER: 0x2800,
    TEXTURE_WRAP_S: 0x2802,
    TEXTURE_WRAP_T: 0x2803,
    LINEAR: 0x2601,
    NEAREST: 0x2600,
    CLAMP_TO_EDGE: 0x812f,
    RGBA: 0x1908,
    UNSIGNED_BYTE: 0x1401,
    BLEND: 0x0be2,
    SRC_ALPHA: 0x0302,
    ONE_MINUS_SRC_ALPHA: 0x0303,
    DEPTH_TEST: 0x0b71,
    CULL_FACE: 0x0b44,
    COLOR_BUFFER_BIT: 0x4000,

    createShader: vi.fn(() => ({ id: nextId++ })),
    shaderSource: noop,
    compileShader: vi.fn(() => {
      recorder.shadersCompiled++;
    }),
    getShaderParameter: vi.fn((_shader: unknown, pname: number) =>
      pname === 0x8b81 ? !options.failCompile : true,
    ),
    getShaderInfoLog: vi.fn(() => (options.failCompile ? 'mock compile error' : '')),
    deleteShader: noop,

    createProgram: vi.fn(() => ({ id: nextId++ })),
    attachShader: noop,
    linkProgram: vi.fn(() => {
      recorder.programsLinked++;
    }),
    getProgramParameter: vi.fn(() => true),
    getProgramInfoLog: vi.fn(() => ''),
    deleteProgram: vi.fn(() => {
      recorder.deletedPrograms++;
    }),
    useProgram: noop,
    getUniformLocation: vi.fn((_prog: unknown, name: string) => ({ name })),

    uniform1f: noop,
    uniform1i: noop,
    uniform2f: noop,
    uniform3f: noop,
    uniform4f: noop,

    createVertexArray: vi.fn(() => {
      recorder.vaosCreated++;
      return { id: nextId++ };
    }),
    bindVertexArray: noop,
    deleteVertexArray: vi.fn(() => {
      recorder.deletedVaos++;
    }),

    createBuffer: vi.fn(() => {
      recorder.buffersCreated++;
      return { id: nextId++ };
    }),
    bindBuffer: noop,
    bufferData: noop,
    deleteBuffer: vi.fn(() => {
      recorder.deletedBuffers++;
    }),

    enableVertexAttribArray: noop,
    vertexAttribPointer: noop,
    vertexAttribDivisor: vi.fn((index: number, divisor: number) => {
      recorder.divisorsSet.push({ index, divisor });
    }),

    createTexture: vi.fn(() => {
      recorder.texturesCreated++;
      return { id: nextId++ };
    }),
    activeTexture: noop,
    bindTexture: noop,
    texParameteri: noop,
    texImage2D: noop,
    texSubImage2D: vi.fn(() => {
      recorder.texSubImageCalls++;
    }),
    deleteTexture: vi.fn(() => {
      recorder.deletedTextures++;
    }),

    enable: noop,
    disable: noop,
    blendFunc: noop,
    viewport: noop,
    clearColor: noop,
    clear: noop,
    drawArrays: vi.fn(() => {
      recorder.drawArraysCalls++;
    }),
    drawArraysInstanced: vi.fn((mode: number, first: number, count: number, instances: number) => {
      recorder.drawArraysInstancedCalls.push({ mode, first, count, instances });
    }),
    finish: vi.fn(() => {
      recorder.finishCalls++;
    }),
  } as unknown as WebGL2RenderingContext;

  recorder.gl = gl;
  return recorder;
}

function createMock2DContext(): CanvasRenderingContext2D {
  const noop = vi.fn();
  return {
    save: noop,
    restore: noop,
    setTransform: noop,
    translate: noop,
    scale: noop,
    fillRect: noop,
    fillText: noop,
    beginPath: noop,
    moveTo: noop,
    lineTo: noop,
    quadraticCurveTo: noop,
    closePath: noop,
    fill: noop,
    stroke: noop,
    arc: noop,
    globalAlpha: 1,
    fillStyle: '',
    strokeStyle: '',
    lineWidth: 1,
    font: '',
    textBaseline: 'top',
  } as unknown as CanvasRenderingContext2D;
}

describe('test_lod_hysteresis_and_status_rim_states', () => {
  it('enforces ±8% hysteresis around 60 px (56/64) and 240 px (224/256) boundaries', () => {
    expect(LOD_MEDIUM_TO_FAR_PX).toBe(56);
    expect(LOD_FAR_TO_MEDIUM_PX).toBe(64);
    expect(LOD_CLOSE_TO_MEDIUM_PX).toBe(224);
    expect(LOD_MEDIUM_TO_CLOSE_PX).toBe(256);

    // Stateless initial classification
    expect(selectLodTier(59.9)).toBe('far');
    expect(selectLodTier(60)).toBe('medium');
    expect(selectLodTier(239.9)).toBe('medium');
    expect(selectLodTier(240)).toBe('close');

    // Oscillating in [57, 63] never flips tier
    let tier = selectLodTier(50);
    expect(tier).toBe('far');
    for (const w of [57, 60, 63, 58, 63.9]) {
      tier = selectLodTier(w, tier);
      expect(tier).toBe('far');
    }
    tier = selectLodTier(64, tier);
    expect(tier).toBe('medium');
    for (const w of [63, 60, 57, 62, 56.1]) {
      tier = selectLodTier(w, tier);
      expect(tier).toBe('medium');
    }
    tier = selectLodTier(56, tier);
    expect(tier).toBe('far');

    // Oscillating in [225, 255] never flips Medium <-> Close
    tier = selectLodTier(120);
    for (const w of [225, 240, 255, 230, 255.9]) {
      tier = selectLodTier(w, tier);
      expect(tier).toBe('medium');
    }
    tier = selectLodTier(256, tier);
    expect(tier).toBe('close');
    for (const w of [255, 240, 225, 224.1]) {
      tier = selectLodTier(w, tier);
      expect(tier).toBe('close');
    }
    tier = selectLodTier(224, tier);
    expect(tier).toBe('medium');

    // Direct jump Far -> Close and Close -> Far
    expect(selectLodTier(300, 'far')).toBe('close');
    expect(selectLodTier(40, 'close')).toBe('far');
  });

  it('maps semantic status rims and smoothly interpolates crimson->emerald anti-halting recovery', () => {
    expect(resolveStatusRimColor('running')).toBe(STATUS_RIM_COLORS.running);
    expect(resolveStatusRimColor('awaiting_input')).toBe('#F59E0B');
    expect(resolveStatusRimColor('error')).toBe('#F43F5E');
    expect(resolveStatusRimColor('completed')).toBe('#64748B');

    expect(resolveStatusRimColor('anti_halting', 0)).toBe('rgb(239, 68, 68)');
    expect(resolveStatusRimColor('anti_halting', 0.5)).toBe('rgb(128, 127, 99)');
    expect(resolveStatusRimColor('anti_halting_recovered', 1)).toBe('rgb(16, 185, 129)');

    const [r0, g0, b0, a0] = resolveStatusRimRgba('anti_halting', 0, 0.75);
    expect(r0).toBeCloseTo(0xef / 255, 4);
    expect(g0).toBeCloseTo(0x44 / 255, 4);
    expect(b0).toBeCloseTo(0x44 / 255, 4);
    expect(a0).toBe(0.75);

    const [r1, g1, b1] = resolveStatusRimRgba('anti_halting_recovered', 1);
    expect(r1).toBeCloseTo(0x10 / 255, 4);
    expect(g1).toBeCloseTo(0xb9 / 255, 4);
    expect(b1).toBeCloseTo(0x81 / 255, 4);

    // Hex parsing handles 3-char, 6-char, and malformed fallback
    expect(parseHexColorRgba('#fff')[0]).toBe(1);
    expect(parseHexColorRgba('#000000')[2]).toBe(0);
    expect(parseHexColorRgba('invalid')[0]).toBeCloseTo(0x3b / 255, 4);
  });
});

describe('HiDPI Monospace GlyphAtlas caching & dynamic LRU page', () => {
  it('pre-bakes ASCII styles, Latin-1, Box Drawing, and Block Elements with valid UVs', () => {
    const atlas = new GlyphAtlas({
      dpr: 2,
      fontSizePx: 14,
      atlasWidth: 2048,
      atlasHeight: 2048,
      forceSoftwareBackend: true,
    });

    const stats = atlas.getStats();
    expect(stats.backend).toBe('software');
    expect(stats.pinnedCount).toBeGreaterThan(500);
    expect(stats.dynamicCapacity).toBeGreaterThan(100);
    expect(atlas.needsFullUpload()).toBe(true);

    // Pre-baked glyphs hit cache without incrementing misses
    const aNorm = atlas.getCodepointGlyph('A'.charCodeAt(0), GLYPH_STYLE_NORMAL);
    const aBold = atlas.getCodepointGlyph('A'.charCodeAt(0), GLYPH_STYLE_BOLD);
    const aItalic = atlas.getCodepointGlyph('A'.charCodeAt(0), GLYPH_STYLE_ITALIC);
    const aBI = atlas.getCodepointGlyph('A'.charCodeAt(0), GLYPH_STYLE_BOLD_ITALIC);
    const boxChar = atlas.getGlyph('─');
    const blockChar = atlas.getGlyph('█');

    expect(aNorm.pinned).toBe(true);
    expect(aBold.pinned).toBe(true);
    expect(aItalic.pinned).toBe(true);
    expect(aBI.pinned).toBe(true);
    expect(boxChar.pinned).toBe(true);
    expect(blockChar.pinned).toBe(true);
    expect(new Set([aNorm.slotIndex, aBold.slotIndex, aItalic.slotIndex, aBI.slotIndex]).size).toBe(
      4,
    );

    for (const g of [aNorm, aBold, boxChar, blockChar]) {
      expect(g.u0).toBeGreaterThanOrEqual(0);
      expect(g.v0).toBeGreaterThanOrEqual(0);
      expect(g.u1).toBeGreaterThan(g.u0);
      expect(g.v1).toBeGreaterThan(g.v0);
      expect(g.u1).toBeLessThanOrEqual(1);
      expect(g.v1).toBeLessThanOrEqual(1);
    }

    expect(atlas.getStats().misses).toBe(0);
    expect(atlas.getStats().hits).toBe(6);

    // Helper converts AHCF SGR attrs cleanly
    expect(cellAttrsToGlyphStyle(0)).toBe(GLYPH_STYLE_NORMAL);
    expect(cellAttrsToGlyphStyle(CELL_ATTR_BOLD)).toBe(GLYPH_STYLE_BOLD);
    expect(cellAttrsToGlyphStyle(CELL_ATTR_ITALIC)).toBe(GLYPH_STYLE_ITALIC);
    expect(cellAttrsToGlyphStyle(CELL_ATTR_BOLD | CELL_ATTR_ITALIC)).toBe(GLYPH_STYLE_BOLD_ITALIC);

    atlas.dispose();
  });

  it('caches dynamic Unicode/emoji glyphs with bounded LRU eviction and tracks dirty upload slots', () => {
    const atlas = new GlyphAtlas({
      atlasWidth: 1024,
      atlasHeight: 1024,
      maxDynamicSlots: 3,
      forceSoftwareBackend: true,
    });
    atlas.markFullUploaded();
    expect(atlas.needsFullUpload()).toBe(false);

    const g1 = atlas.getGlyph('🚀');
    const g2 = atlas.getGlyph('🦀');
    const g3 = atlas.getGlyph('🧪');
    expect(g1.pinned).toBe(false);
    expect(g3.pinned).toBe(false);
    expect(new Set([g1.slotIndex, g2.slotIndex, g3.slotIndex]).size).toBe(3);
    expect(atlas.getStats().dynamicCount).toBe(3);
    expect(atlas.getStats().evictions).toBe(0);

    // Dirty regions contain exactly the 3 newly rasterized slots with RGBA pixels
    const dirty1 = atlas.consumeDirtyRegions();
    expect(dirty1).toHaveLength(3);
    for (const r of dirty1) {
      expect(r.pixels?.byteLength).toBe(r.width * r.height * 4);
      // Verify non-empty software rasterization
      expect(r.pixels?.some(v => v > 0)).toBe(true);
    }
    expect(atlas.consumeDirtyRegions()).toHaveLength(0);

    // Touch g1 so g2 becomes the LRU entry
    const g1Again = atlas.getGlyph('🚀');
    expect(g1Again.slotIndex).toBe(g1.slotIndex);

    // Inserting g4 must evict g2 (oldest) and reuse its slot, keeping g1 & g3 intact
    const g4 = atlas.getGlyph('🔥');
    expect(g4.slotIndex).toBe(g2.slotIndex);
    expect(atlas.hasGlyph('🚀')).toBe(true);
    expect(atlas.hasGlyph('🦀')).toBe(false);
    expect(atlas.hasGlyph('🧪')).toBe(true);
    expect(atlas.hasGlyph('🔥')).toBe(true);
    expect(atlas.getStats().evictions).toBe(1);

    // Pinned ASCII glyphs are never evicted
    expect(atlas.hasGlyph('A')).toBe(true);
    expect(atlas.consumeDirtyRegions()).toHaveLength(1);

    atlas.dispose();
  });
});

describe('WebGL2Renderer 4-pass instanced pipeline & Canvas2D fallback', () => {
  it('compiles all GLSL ES 3.00 shaders, executes all 4 LOD passes, caches Medium-LOD rasters, and cleans up on dispose', async () => {
    // Sanity-check all 7 shader sources declare #version 300 es
    for (const pair of Object.values(WEBGL2_SHADERS)) {
      expect(pair.vert.trimStart().startsWith('#version 300 es')).toBe(true);
      expect(pair.frag.trimStart().startsWith('#version 300 es')).toBe(true);
    }

    const mockGl = createMockWebGL2Context();
    const renderer = new WebGL2Renderer(mockGl.gl, {
      glyphAtlasOptions: { forceSoftwareBackend: true },
    });

    expect(renderer.backend).toBe('webgl2');
    expect(mockGl.programsLinked).toBe(7);
    expect(mockGl.shadersCompiled).toBe(14);
    expect(mockGl.vaosCreated).toBe(7);
    expect(mockGl.texturesCreated).toBe(2);
    expect(mockGl.divisorsSet.some(d => d.divisor === 1)).toBe(true);

    // Build a realistic mixed-LOD frame containing Far, Medium, and Close panes + clusters + edges + time rings
    const fixture = await createSyntheticReplayFixture({
      seed: 17,
      sessionCount: 12,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const clusterLayout = computeMilestoneClusterLayout(fixture.manifest);
    const treeLayout = computeHierarchyTreeLayout(fixture.manifest);

    // Construct a Close-LOD grid exercising 24-bit TrueColor, inverse, dim, bold, italic, underline, and emoji
    const grid = createTerminalCellGrid(40, 12, ['🚀']);
    grid.tsMs = fixture.manifest.time_range.start_ms + 5000;
    grid.cursor = { col: 5, row: 2, visible: true, style: 'beam' };
    const sample = 'Hello WebGL2!';
    for (let i = 0; i < sample.length; i++) {
      grid.codepoints[i] = sample.charCodeAt(i);
      grid.fgRgba[i] = packRgba(56, 189, 248, 255);
      grid.bgRgba[i] = i < 5 ? packRgba(30, 41, 59, 255) : 0;
      grid.attrs[i] =
        (i === 0 ? CELL_ATTR_BOLD : 0) |
        (i === 1 ? CELL_ATTR_ITALIC : 0) |
        (i === 2 ? CELL_ATTR_UNDERLINE : 0) |
        (i === 3 ? CELL_ATTR_INVERSE : 0) |
        (i === 4 ? CELL_ATTR_DIM : 0);
    }
    const medRaster = computeMedLodRaster(grid);

    const s0 = fixture.manifest.sessions[0]!;
    const s1 = fixture.manifest.sessions[1]!;
    const s2 = fixture.manifest.sessions[2]!;

    const visiblePanes: RenderPaneItem[] = [
      {
        session: s0,
        rect: { x: 0, y: 0, width: 480, height: 348 },
        lifecycle: {
          phase: 'active',
          visible: true,
          interactive: true,
          scale: 1,
          opacity: 1,
          phaseProgress: 0.5,
          effectiveContentTsMs: s0.started_at_ms + 1000,
          status: 'running',
          antiHaltingRecoveryProgress: 0,
        },
        lod: 'far',
        projectedWidthPx: 42,
        throughput: { bytesPerSec: 18500, normalizedHeat: 0.78 },
      },
      {
        session: s1,
        rect: { x: 600, y: 0, width: 480, height: 348 },
        lifecycle: {
          phase: 'active',
          visible: true,
          interactive: true,
          scale: 1,
          opacity: 1,
          phaseProgress: 0.5,
          effectiveContentTsMs: s1.started_at_ms + 1000,
          status: 'anti_halting',
          antiHaltingRecoveryProgress: 0.45,
        },
        lod: 'medium',
        projectedWidthPx: 140,
        throughput: { bytesPerSec: 9400, normalizedHeat: 0.65 },
        medLodRaster: medRaster,
      },
      {
        session: s2,
        rect: { x: 1200, y: 0, width: 480, height: 348 },
        lifecycle: {
          phase: 'active',
          visible: true,
          interactive: true,
          scale: 1,
          opacity: 1,
          phaseProgress: 0.5,
          effectiveContentTsMs: s2.started_at_ms + 1000,
          status: 'awaiting_input',
          antiHaltingRecoveryProgress: 0,
        },
        lod: 'close',
        projectedWidthPx: 320,
        throughput: { bytesPerSec: 3200, normalizedHeat: 0.5 },
        cellGrid: grid,
      },
    ];

    const frame: SceneRenderFrame = {
      frameIdx: 1,
      globalTimeMs: fixture.manifest.time_range.start_ms + 50000,
      videoTimeS: 2.0, // blinkOn === true
      camera: { cx: 600, cy: 200, zoom: 0.5 },
      viewportWidth: 1920,
      viewportHeight: 1080,
      dpr: 1,
      visiblePanes,
      activePaneCount: 3,
      totalPaneCount: 12,
      layoutMode: 'milestone_cluster',
      clusters: clusterLayout.clusters,
      edges: treeLayout.edges,
      timeRings: [{ cx: 0, cy: 0, radius: 900, elapsedMs: 30000, label: '+30s' }],
    };

    renderer.resize(1920, 1080, 1);
    renderer.render(frame);

    const stats1 = renderer.getLastRenderStats();
    expect(stats1.farPanes).toBe(1);
    expect(stats1.mediumPanes).toBe(1);
    expect(stats1.closePanes).toBe(1);
    expect(stats1.clusterCount).toBe(clusterLayout.clusters.length);
    expect(stats1.edgeCount).toBeGreaterThan(0);
    expect(stats1.timeRingCount).toBe(1);
    expect(stats1.glyphInstances).toBeGreaterThan(sample.length);
    expect(stats1.solidQuadInstances).toBeGreaterThan(5); // cell bgs + underline + cursor + progress bars
    expect(stats1.rasterUploads).toBe(1);
    expect(stats1.atlasUploads).toBe(1);
    // All 4 passes stay within the §5.4 <= 12 draw-call budget
    expect(stats1.drawCalls).toBeLessThanOrEqual(12);
    expect(stats1.drawCalls).toBe(8);

    // Second render with identical Medium-LOD raster skips redundant texSubImage2D upload!
    renderer.render({ ...frame, frameIdx: 2 });
    const stats2 = renderer.getLastRenderStats();
    expect(stats2.rasterUploads).toBe(0);
    expect(stats2.atlasUploads).toBe(0);

    renderer.flush();
    expect(mockGl.finishCalls).toBe(1);

    renderer.dispose();
    expect(mockGl.deletedPrograms).toBe(7);
    expect(mockGl.deletedVaos).toBe(7);
    expect(mockGl.deletedTextures).toBe(2);
    expect(mockGl.deletedBuffers).toBe(mockGl.buffersCreated);
  });

  it('automatically falls back to Canvas2DRenderer when WebGL2 is unavailable or fails shader compile', async () => {
    const mock2d = createMock2DContext();
    const fallbackReasons: unknown[] = [];

    // Case 1: getContext('webgl2') returns null (headless software context)
    const canvasNoWebgl = {
      width: 1280,
      height: 720,
      getContext: vi.fn((type: string) => (type === '2d' ? mock2d : null)),
    } as unknown as HTMLCanvasElement;

    const r1 = createSceneRenderer(canvasNoWebgl, {
      onFallback: err => fallbackReasons.push(err),
    });
    expect(r1).toBeInstanceOf(Canvas2DRenderer);
    expect(r1.backend).toBe('canvas2d');
    expect(fallbackReasons).toHaveLength(1);

    // Case 2: WebGL2 context exists but shader compile fails -> still falls back cleanly!
    const brokenGl = createMockWebGL2Context({ failCompile: true }).gl;
    const canvasBrokenWebgl = {
      width: 1280,
      height: 720,
      getContext: vi.fn((type: string) => (type === 'webgl2' ? brokenGl : mock2d)),
    } as unknown as HTMLCanvasElement;

    const r2 = createSceneRenderer(canvasBrokenWebgl, {
      onFallback: err => fallbackReasons.push(err),
    });
    expect(r2).toBeInstanceOf(Canvas2DRenderer);
    expect(r2.backend).toBe('canvas2d');
    expect(fallbackReasons).toHaveLength(2);

    // Case 3: Working WebGL2 context returns WebGL2Renderer
    const workingGl = createMockWebGL2Context().gl;
    const canvasWorkingWebgl = {
      width: 1280,
      height: 720,
      getContext: vi.fn((type: string) => (type === 'webgl2' ? workingGl : mock2d)),
    } as unknown as HTMLCanvasElement;

    const r3 = createSceneRenderer(canvasWorkingWebgl, {
      glyphAtlasOptions: { forceSoftwareBackend: true },
    });
    expect(r3).toBeInstanceOf(WebGL2Renderer);
    expect(r3.backend).toBe('webgl2');

    // End-to-end scene step through fallback Canvas2DRenderer across hierarchy_tree & milestone_cluster
    const fixture = await createSyntheticReplayFixture({
      seed: 12,
      sessionCount: 10,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const camera = new Camera2D({}, { width: 1280, height: 720, dpr: 1 });
    const scene = new CanvasReplayScene(loader, {
      camera,
      renderer: r1,
      layoutMode: 'hierarchy_tree',
      autoFitCamera: true,
    });
    await scene.stepFrame(0, fixture.manifest.time_range.start_ms + 15000, { statelessLod: true });
    scene.setLayoutMode('milestone_cluster');
    await scene.stepFrame(1, fixture.manifest.time_range.start_ms + 15000, { statelessLod: true });
    scene.setLayoutMode('timeline_spiral');
    await scene.stepFrame(2, fixture.manifest.time_range.start_ms + 15000, { statelessLod: true });

    scene.dispose();
    r2.dispose();
    r3.dispose();
    loader.dispose();
  });
});
