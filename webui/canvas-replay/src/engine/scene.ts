/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unified scene state coordinator and deterministic `stepFrame(frameIdx, globalTimeMs)`
 * entrypoint driving both interactive playback (`rAF`) and offline headless
 * 4K60 export (`window.__AH_REPLAY_STEP__`) through the exact same state machine
 * (`ICSR-AREQ4`, `ICSR-AREQ6`, `ICSR-AREQ11`).
 */

import type { MedLodRaster, TerminalCellGrid } from '../codec/ahcf';
import type { ReplayManifest, SessionEntry } from '../codec/manifest';
import type { ChunkLoader } from '../data/chunk-loader';
import {
  createLayoutProvider,
  type ClusterHalo,
  type LayoutMode,
  type LayoutOptions,
  type SpawnEdge,
  type TimeRingContour,
} from '../layout/index';
import type { RenderPaneItem, SceneRenderFrame, SceneRenderer } from '../render/canvas2d-renderer';
import { selectLodTier, type LodTier } from '../render/lod';
import {
  Camera2D,
  SpatialGridIndex,
  computePaneWorldSize,
  type CameraPose,
  type PositionedPane,
  type WorldRect,
} from './camera';
import { evaluateSessionLifecycle, type LifecycleOptions } from './lifecycle';

export interface LayoutResult {
  panes: Map<string, PositionedPane>;
  bounds: WorldRect;
  mode?: LayoutMode;
  clusters?: readonly ClusterHalo[];
  edges?: readonly SpawnEdge[];
  timeRings?: readonly TimeRingContour[];
}

export type LayoutProvider = (manifest: ReplayManifest) => LayoutResult;

/**
 * Deterministic default grid layout for M1 (zero overlap, sorted by
 * `(started_at_ms, session_id)`). M2 plugs the 4 full spatial layouts
 * (`milestone_cluster`, `host_grid`, `hierarchy_tree`, `timeline_spiral`)
 * into `CanvasReplayScene.setLayoutProvider(...)`.
 */
export function computeDefaultGridLayout(manifest: ReplayManifest, gutter = 48): LayoutResult {
  const sorted = manifest.sessions
    .slice()
    .sort((a, b) => a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id));

  const panes = new Map<string, PositionedPane>();
  if (sorted.length === 0) {
    return { panes, bounds: { x: 0, y: 0, width: 0, height: 0 } };
  }

  const colCount = Math.max(1, Math.ceil(Math.sqrt(sorted.length * 1.4)));
  const rowHeights: number[] = [];
  const colWidths: number[] = new Array<number>(colCount).fill(0);
  const sizes = sorted.map(s => computePaneWorldSize(s.initial_cols, s.initial_rows));

  for (let i = 0; i < sorted.length; i++) {
    const col = i % colCount;
    const row = Math.floor(i / colCount);
    const sz = sizes[i]!;
    colWidths[col] = Math.max(colWidths[col] ?? 0, sz.width);
    rowHeights[row] = Math.max(rowHeights[row] ?? 0, sz.height);
  }

  const colOffsets: number[] = [];
  let cx = 0;
  for (let c = 0; c < colCount; c++) {
    colOffsets.push(cx);
    cx += (colWidths[c] ?? 0) + gutter;
  }

  const rowOffsets: number[] = [];
  let cy = 0;
  for (let r = 0; r < rowHeights.length; r++) {
    rowOffsets.push(cy);
    cy += (rowHeights[r] ?? 0) + gutter;
  }

  let maxX = 0;
  let maxY = 0;
  for (let i = 0; i < sorted.length; i++) {
    const s = sorted[i]!;
    const col = i % colCount;
    const row = Math.floor(i / colCount);
    const sz = sizes[i]!;
    const x = colOffsets[col]!;
    const y = rowOffsets[row]!;
    panes.set(s.session_id, {
      sessionId: s.session_id,
      x,
      y,
      width: sz.width,
      height: sz.height,
    });
    maxX = Math.max(maxX, x + sz.width);
    maxY = Math.max(maxY, y + sz.height);
  }

  return {
    panes,
    bounds: { x: 0, y: 0, width: maxX, height: maxY },
  };
}

export interface StepFrameOptions {
  /** Override presentation time in seconds (defaults to `(globalTimeMs - manifest.time_range.start_ms) / 1000`). */
  videoTimeS?: number;
  /** Optional explicit camera pose for deterministic choreographed/export steps. */
  cameraPose?: CameraPose;
  /** Optional override for lifecycle evaluation options. */
  lifecycleOptions?: LifecycleOptions;
  /** If true, ignores previous LOD hysteresis memory so random frame jumps are 100% order-independent (default: false; export bridge enables this or resets hysteresis). */
  statelessLod?: boolean;
  /** World-unit frustum culling margin (default: 0). */
  frustumMarginWorld?: number;
  /** Optional spotlight dimming multiplier in `[0, 1]` for non-focused panes. */
  spotlightDim?: number;
  /** Optional focused session ID spared from spotlight dimming. */
  focusedSessionId?: string | null;
}

export interface StepFrameResult {
  readonly frameIdx: number;
  readonly globalTimeMs: number;
  readonly replayMs: number;
  readonly videoTimeS: number;
  readonly activePanes: number;
  readonly visiblePanes: number;
  readonly frame: SceneRenderFrame;
}

export interface CanvasReplaySceneOptions {
  camera?: Camera2D;
  renderer?: SceneRenderer;
  layoutProvider?: LayoutProvider;
  /** Built-in M2 spatial layout mode (ignored if `layoutProvider` is supplied). */
  layoutMode?: LayoutMode;
  /** Optional options for `layoutMode`. */
  layoutOptions?: LayoutOptions;
  lifecycleOptions?: LifecycleOptions;
  /** Automatically fit camera to full scene bounds on construction (default: true when camera omitted). */
  autoFitCamera?: boolean;
}

export class CanvasReplayScene {
  readonly manifest: ReplayManifest;
  readonly chunkLoader: ChunkLoader;
  readonly camera: Camera2D;

  private renderer: SceneRenderer | null;
  private lifecycleOptions: LifecycleOptions;
  private layoutProvider: LayoutProvider;
  private layoutMode: LayoutMode | undefined;
  private layoutBounds: WorldRect = { x: 0, y: 0, width: 0, height: 0 };
  private layoutClusters: readonly ClusterHalo[] = [];
  private layoutEdges: readonly SpawnEdge[] = [];
  private layoutTimeRings: readonly TimeRingContour[] = [];
  private paneMap = new Map<string, PositionedPane>();
  private readonly spatialIndex = new SpatialGridIndex<PositionedPane>(1024);
  private readonly sessionById = new Map<string, SessionEntry>();
  private readonly lodMemory = new Map<string, LodTier>();
  private readonly gridPool = new Map<string, TerminalCellGrid>();
  private lastFrame: SceneRenderFrame | null = null;

  constructor(chunkLoader: ChunkLoader, options: CanvasReplaySceneOptions = {}) {
    this.chunkLoader = chunkLoader;
    this.manifest = chunkLoader.manifest;
    this.camera = options.camera ?? new Camera2D();
    this.renderer = options.renderer ?? null;
    this.lifecycleOptions = { ...options.lifecycleOptions };
    this.layoutProvider =
      options.layoutProvider ??
      (options.layoutMode
        ? createLayoutProvider(options.layoutMode, options.layoutOptions)
        : computeDefaultGridLayout);

    for (const s of this.manifest.sessions) {
      this.sessionById.set(s.session_id, s);
    }

    this.recomputeLayout();

    const shouldAutoFit = options.autoFitCamera ?? options.camera === undefined;
    if (shouldAutoFit && this.layoutBounds.width > 0 && this.layoutBounds.height > 0) {
      this.camera.setPose(this.camera.computeFitPose(this.layoutBounds, 80));
    }
  }

  setRenderer(renderer: SceneRenderer | null): void {
    this.renderer = renderer;
  }

  setLifecycleOptions(options: LifecycleOptions): void {
    this.lifecycleOptions = { ...options };
  }

  setLayoutProvider(provider: LayoutProvider): void {
    this.layoutProvider = provider;
    this.recomputeLayout();
  }

  /**
   * Switch to one of the four deterministic M2 spatial layout modes at runtime.
   */
  setLayoutMode(mode: LayoutMode, options: LayoutOptions = {}): void {
    this.layoutProvider = createLayoutProvider(mode, options);
    this.recomputeLayout();
  }

  getLayoutMode(): LayoutMode | undefined {
    return this.layoutMode;
  }

  getClusters(): readonly ClusterHalo[] {
    return this.layoutClusters;
  }

  getSpawnEdges(): readonly SpawnEdge[] {
    return this.layoutEdges;
  }

  getTimeRings(): readonly TimeRingContour[] {
    return this.layoutTimeRings;
  }

  recomputeLayout(): void {
    const res = this.layoutProvider(this.manifest);
    this.paneMap = res.panes;
    this.layoutBounds = res.bounds;
    this.layoutMode = res.mode;
    this.layoutClusters = res.clusters ?? [];
    this.layoutEdges = res.edges ?? [];
    this.layoutTimeRings = res.timeRings ?? [];
    this.spatialIndex.rebuild(Array.from(this.paneMap.values()));
  }

  getLayoutBounds(): WorldRect {
    return { ...this.layoutBounds };
  }

  getPaneRect(sessionId: string): PositionedPane | undefined {
    return this.paneMap.get(sessionId);
  }

  getLastFrame(): SceneRenderFrame | null {
    return this.lastFrame;
  }

  resetLodHysteresis(): void {
    this.lodMemory.clear();
  }

  hitTestScreen(screenX: number, screenY: number, globalTimeMs: number): SessionEntry | null {
    const world = this.camera.screenToWorld(screenX, screenY);
    const pane = this.spatialIndex.hitTest(world.x, world.y);
    if (!pane) return null;
    const session = this.sessionById.get(pane.sessionId);
    if (!session) return null;
    const lc = evaluateSessionLifecycle(session, globalTimeMs, this.lifecycleOptions);
    return lc.interactive ? session : null;
  }

  /**
   * Unified deterministic frame step:
   *   1. Updates camera pose (if provided) and playhead hint for LRU cache.
   *   2. Frustum-culls panes against the camera viewport.
   *   3. Evaluates pure deterministic session lifecycle curves at `globalTimeMs`.
   *   4. Selects 3-tier LOD and performs LOD-aware chunk decoding (`far` O(1),
   *      `medium` raster-only, `close` full keyframe + sparse delta grid).
   *   5. Renders the immutable `SceneRenderFrame` via the attached renderer.
   */
  async stepFrame(
    frameIdx: number,
    globalTimeMs: number,
    options: StepFrameOptions = {},
  ): Promise<StepFrameResult> {
    if (options.cameraPose) {
      this.camera.setPose(options.cameraPose);
    }

    const videoTimeS =
      options.videoTimeS ?? (globalTimeMs - this.manifest.time_range.start_ms) / 1000;
    const lcOpts = options.lifecycleOptions ?? this.lifecycleOptions;

    this.chunkLoader.setPlayheadTsMs(globalTimeMs);

    // Count total active sessions across the whole fleet deterministically.
    let activePaneCount = 0;
    for (const session of this.manifest.sessions) {
      if (globalTimeMs >= session.started_at_ms && globalTimeMs <= session.ended_at_ms) {
        activePaneCount++;
      }
    }

    const culled = this.camera.cullVisiblePanes(this.spatialIndex, options.frustumMarginWorld ?? 0);
    // Deterministic draw order: sorted by (started_at_ms, session_id).
    culled.sort((a, b) => {
      const sa = this.sessionById.get(a.pane.sessionId);
      const sb = this.sessionById.get(b.pane.sessionId);
      const dt = (sa?.started_at_ms ?? 0) - (sb?.started_at_ms ?? 0);
      return dt !== 0 ? dt : a.pane.sessionId.localeCompare(b.pane.sessionId);
    });

    const visiblePanes: RenderPaneItem[] = [];
    const decodeJobs: Promise<void>[] = [];

    for (const entry of culled) {
      const session = this.sessionById.get(entry.pane.sessionId);
      if (!session) continue;

      const lifecycle = evaluateSessionLifecycle(session, globalTimeMs, lcOpts);
      if (!lifecycle.visible) continue;

      const prevLod = options.statelessLod ? undefined : this.lodMemory.get(session.session_id);
      const lod = selectLodTier(entry.projectedWidthPx, prevLod);
      if (!options.statelessLod) {
        this.lodMemory.set(session.session_id, lod);
      }

      const throughput = this.chunkLoader.sampleSessionFar(
        session.session_id,
        lifecycle.effectiveContentTsMs,
      );

      const item: {
        session: SessionEntry;
        rect: WorldRect;
        lifecycle: typeof lifecycle;
        lod: LodTier;
        projectedWidthPx: number;
        throughput: typeof throughput;
        medLodRaster?: MedLodRaster | null;
        cellGrid?: TerminalCellGrid | null;
      } = {
        session,
        rect: {
          x: entry.pane.x,
          y: entry.pane.y,
          width: entry.pane.width,
          height: entry.pane.height,
        },
        lifecycle,
        lod,
        projectedWidthPx: entry.projectedWidthPx,
        throughput,
      };

      visiblePanes.push(item);

      if (lod === 'close') {
        decodeJobs.push(
          (async () => {
            const reuse = options.statelessLod ? undefined : this.gridPool.get(session.session_id);
            const grid = await this.chunkLoader.seekSessionClose(
              session.session_id,
              lifecycle.effectiveContentTsMs,
              reuse,
            );
            if (grid && !options.statelessLod) {
              this.gridPool.set(session.session_id, grid);
            }
            item.cellGrid = grid;
          })(),
        );
      } else if (lod === 'medium') {
        decodeJobs.push(
          (async () => {
            item.medLodRaster = await this.chunkLoader.seekSessionMedium(
              session.session_id,
              lifecycle.effectiveContentTsMs,
            );
          })(),
        );
      }
    }

    await Promise.all(decodeJobs);

    const frame: SceneRenderFrame = {
      frameIdx,
      globalTimeMs,
      videoTimeS,
      camera: this.camera.getPose(),
      viewportWidth: this.camera.viewportWidth,
      viewportHeight: this.camera.viewportHeight,
      dpr: this.camera.dpr,
      visiblePanes,
      activePaneCount,
      totalPaneCount: this.manifest.sessions.length,
      ...(this.layoutMode !== undefined ? { layoutMode: this.layoutMode } : {}),
      ...(this.layoutClusters.length > 0 ? { clusters: this.layoutClusters } : {}),
      ...(this.layoutEdges.length > 0 ? { edges: this.layoutEdges } : {}),
      ...(this.layoutTimeRings.length > 0 ? { timeRings: this.layoutTimeRings } : {}),
      ...(options.spotlightDim !== undefined ? { spotlightDim: options.spotlightDim } : {}),
      ...(options.focusedSessionId !== undefined
        ? { focusedSessionId: options.focusedSessionId }
        : {}),
    };

    this.lastFrame = frame;
    if (this.renderer) {
      this.renderer.render(frame);
    }

    return {
      frameIdx,
      globalTimeMs,
      replayMs: globalTimeMs,
      videoTimeS,
      activePanes: activePaneCount,
      visiblePanes: visiblePanes.length,
      frame,
    };
  }

  dispose(): void {
    this.renderer?.dispose();
    this.gridPool.clear();
    this.lodMemory.clear();
  }
}
