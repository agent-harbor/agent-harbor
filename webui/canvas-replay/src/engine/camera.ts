/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Infinite 2D world-space camera controller:
 *   - zoom ∈ [0.05, 4.0]
 *   - zoom-to-pointer anchoring
 *   - damped inertial panning
 *   - van Wijk & Nuij (2003) optimal logarithmic zoom-and-pan smooth flight
 *   - spatial hash index + viewport frustum culling
 *
 * Matches `specs/Infinite-Canvas-Session-Replay.md` §5.1 and `ICSR-AREQ4`.
 */

export const CAMERA_MIN_ZOOM = 0.05;
export const CAMERA_MAX_ZOOM = 4.0;

/** Canonical terminal world-unit dimensions (§5.1): 120x36 -> 720x480 + 28 header. */
export const CANONICAL_COLS = 120;
export const CANONICAL_ROWS = 36;
export const CANONICAL_BODY_WIDTH = 720;
export const CANONICAL_BODY_HEIGHT = 480;
export const PANE_HEADER_HEIGHT = 28;

export interface WorldPoint {
  x: number;
  y: number;
}

export interface ScreenPoint {
  x: number;
  y: number;
}

export interface WorldRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface CameraPose {
  cx: number;
  cy: number;
  zoom: number;
}

export interface ViewportSize {
  width: number;
  height: number;
  dpr: number;
}

export interface PositionedPane extends WorldRect {
  sessionId: string;
}

export interface CulledPane<T extends PositionedPane = PositionedPane> {
  pane: T;
  /** Projected logical CSS width `pane.width * camera.zoom`. */
  screenWidthCss: number;
  /** Projected device pixel width `pane.width * camera.zoom * dpr`. */
  projectedWidthPx: number;
}

/**
 * Compute world-unit pane dimensions for an arbitrary `(cols, rows)` terminal
 * matching §5.1 (`120×36` => `720 × (480 + 28)`).
 */
export function computePaneWorldSize(
  cols: number,
  rows: number,
): { width: number; height: number; bodyHeight: number; headerHeight: number } {
  const width = (cols / CANONICAL_COLS) * CANONICAL_BODY_WIDTH;
  const bodyHeight = (rows / CANONICAL_ROWS) * CANONICAL_BODY_HEIGHT;
  return {
    width,
    bodyHeight,
    headerHeight: PANE_HEADER_HEIGHT,
    height: bodyHeight + PANE_HEADER_HEIGHT,
  };
}

export function clampZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return 1.0;
  return Math.min(CAMERA_MAX_ZOOM, Math.max(CAMERA_MIN_ZOOM, zoom));
}

export function rectsIntersect(a: WorldRect, b: WorldRect): boolean {
  return a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y;
}

// ---------------------------------------------------------------------------
// van Wijk & Nuij (2003) Smooth and Efficient Zooming and Panning
// ---------------------------------------------------------------------------

export interface VanWijkNuijPath {
  readonly from: CameraPose;
  readonly to: CameraPose;
  readonly viewportWidth: number;
  readonly rho: number;
  /** Dimensionless total path length S (>= 0). */
  readonly totalLength: number;
  /** Suggested duration in seconds (at standard velocity V = 0.9). */
  readonly suggestedDurationSec: number;
  readonly isPureZoom: boolean;
  readonly u1: number;
  readonly w0: number;
  readonly w1: number;
  readonly r0: number;
  readonly r1: number;
  readonly dx: number;
  readonly dy: number;
}

export const DEFAULT_VAN_WIJK_RHO = Math.SQRT2; // ~1.4142

/**
 * Precompute a van Wijk & Nuij (2003) optimal logarithmic pan-and-zoom flight
 * trajectory between `from` and `to`.
 */
export function computeVanWijkNuijPath(
  from: CameraPose,
  to: CameraPose,
  viewportWidth: number,
  rho = DEFAULT_VAN_WIJK_RHO,
): VanWijkNuijPath {
  const safeVpW = Math.max(1, viewportWidth);
  const safeRho = Math.max(0.1, rho);
  const z0 = clampZoom(from.zoom);
  const z1 = clampZoom(to.zoom);
  const w0 = safeVpW / z0;
  const w1 = safeVpW / z1;
  const dx = to.cx - from.cx;
  const dy = to.cy - from.cy;
  const u1 = Math.hypot(dx, dy);

  const clampedFrom: CameraPose = { cx: from.cx, cy: from.cy, zoom: z0 };
  const clampedTo: CameraPose = { cx: to.cx, cy: to.cy, zoom: z1 };

  if (u1 < 1e-6) {
    const totalLength = Math.abs(Math.log(w1 / w0)) / safeRho;
    return {
      from: clampedFrom,
      to: clampedTo,
      viewportWidth: safeVpW,
      rho: safeRho,
      totalLength,
      suggestedDurationSec: Math.max(0.25, Math.min(3.0, totalLength / 1.4)),
      isPureZoom: true,
      u1: 0,
      w0,
      w1,
      r0: 0,
      r1: 0,
      dx: 0,
      dy: 0,
    };
  }

  const rho2 = safeRho * safeRho;
  const rho4 = rho2 * rho2;
  const wDiffSq = w1 * w1 - w0 * w0;
  const u1Sq = u1 * u1;

  const b0 = (wDiffSq + rho4 * u1Sq) / (2 * w0 * rho2 * u1);
  const b1 = (wDiffSq - rho4 * u1Sq) / (2 * w1 * rho2 * u1);

  // r_i = ln(-b_i + sqrt(b_i^2 + 1)) = -asinh(b_i) (numerically stable for large |b_i|).
  const r0 = -Math.asinh(b0);
  const r1 = -Math.asinh(b1);
  const totalLength = Math.abs(r1 - r0) / safeRho;

  return {
    from: clampedFrom,
    to: clampedTo,
    viewportWidth: safeVpW,
    rho: safeRho,
    totalLength,
    suggestedDurationSec: Math.max(0.25, Math.min(3.5, totalLength / 1.4)),
    isPureZoom: false,
    u1,
    w0,
    w1,
    r0,
    r1,
    dx,
    dy,
  };
}

/**
 * Evaluate a precomputed van Wijk & Nuij trajectory at normalized progress
 * `t ∈ [0, 1]`. Guarantees exact endpoints at `t = 0` and `t = 1`.
 */
export function evaluateVanWijkNuijPath(path: VanWijkNuijPath, t: number): CameraPose {
  if (t <= 0 || path.totalLength < 1e-9) {
    return t >= 1 ? { ...path.to } : { ...path.from };
  }
  if (t >= 1) {
    return { ...path.to };
  }

  const s = t * path.totalLength;
  if (path.isPureZoom) {
    const sign = path.w1 >= path.w0 ? 1 : -1;
    const w = path.w0 * Math.exp(sign * path.rho * s);
    return {
      cx: path.from.cx,
      cy: path.from.cy,
      zoom: clampZoom(path.viewportWidth / w),
    };
  }

  const sign = path.r1 >= path.r0 ? 1 : -1;
  const arg = sign * path.rho * s + path.r0;
  const coshR0 = Math.cosh(path.r0);
  const w = (path.w0 * coshR0) / Math.cosh(arg);
  const u = (path.w0 / (path.rho * path.rho)) * (coshR0 * Math.tanh(arg) - Math.sinh(path.r0));
  const frac = Math.min(1, Math.max(0, u / path.u1));

  return {
    cx: path.from.cx + path.dx * frac,
    cy: path.from.cy + path.dy * frac,
    zoom: clampZoom(path.viewportWidth / w),
  };
}

/** Cubic ease-in-out helper for smooth camera flights. */
export function easeInOutCubic(t: number): number {
  const c = Math.min(1, Math.max(0, t));
  return c < 0.5 ? 4 * c * c * c : 1 - Math.pow(-2 * c + 2, 3) / 2;
}

// ---------------------------------------------------------------------------
// Spatial Hash Index for O(visible) Frustum Culling
// ---------------------------------------------------------------------------

export class SpatialGridIndex<T extends PositionedPane> {
  private readonly cellSize: number;
  private readonly cells = new Map<string, T[]>();
  private items: T[] = [];

  constructor(cellSize = 1024) {
    this.cellSize = Math.max(64, cellSize);
  }

  rebuild(panes: readonly T[]): void {
    this.cells.clear();
    this.items = panes.slice();
    for (const pane of panes) {
      const minCx = Math.floor(pane.x / this.cellSize);
      const maxCx = Math.floor((pane.x + pane.width) / this.cellSize);
      const minCy = Math.floor(pane.y / this.cellSize);
      const maxCy = Math.floor((pane.y + pane.height) / this.cellSize);
      for (let cy = minCy; cy <= maxCy; cy++) {
        for (let cx = minCx; cx <= maxCx; cx++) {
          const key = `${cx},${cy}`;
          let bucket = this.cells.get(key);
          if (!bucket) {
            bucket = [];
            this.cells.set(key, bucket);
          }
          bucket.push(pane);
        }
      }
    }
  }

  queryRect(rect: WorldRect): T[] {
    if (this.items.length === 0) return [];
    const minCx = Math.floor(rect.x / this.cellSize);
    const maxCx = Math.floor((rect.x + rect.width) / this.cellSize);
    const minCy = Math.floor(rect.y / this.cellSize);
    const maxCy = Math.floor((rect.y + rect.height) / this.cellSize);

    // If the frustum covers a massive number of grid cells (e.g. extreme zoom-out),
    // linear scan over items avoids excessive cell-key allocations.
    const cellCount = (maxCx - minCx + 1) * (maxCy - minCy + 1);
    if (cellCount > this.items.length * 2) {
      return this.items.filter(pane => rectsIntersect(pane, rect));
    }

    const seen = new Set<string>();
    const out: T[] = [];
    for (let cy = minCy; cy <= maxCy; cy++) {
      for (let cx = minCx; cx <= maxCx; cx++) {
        const bucket = this.cells.get(`${cx},${cy}`);
        if (!bucket) continue;
        for (const pane of bucket) {
          if (seen.has(pane.sessionId)) continue;
          if (rectsIntersect(pane, rect)) {
            seen.add(pane.sessionId);
            out.push(pane);
          }
        }
      }
    }
    return out;
  }

  hitTest(worldX: number, worldY: number): T | null {
    const cx = Math.floor(worldX / this.cellSize);
    const cy = Math.floor(worldY / this.cellSize);
    const bucket = this.cells.get(`${cx},${cy}`);
    if (!bucket) return null;
    for (let i = bucket.length - 1; i >= 0; i--) {
      const p = bucket[i]!;
      if (worldX >= p.x && worldX <= p.x + p.width && worldY >= p.y && worldY <= p.y + p.height) {
        return p;
      }
    }
    return null;
  }
}

// ---------------------------------------------------------------------------
// Camera2D Controller
// ---------------------------------------------------------------------------

export interface CameraFlightState {
  path: VanWijkNuijPath;
  startTimeMs: number;
  durationMs: number;
  easing: (t: number) => number;
}

export class Camera2D {
  cx: number;
  cy: number;
  zoom: number;
  viewportWidth: number;
  viewportHeight: number;
  dpr: number;

  /** Inertial pan velocity in world units per second. */
  velocityX = 0;
  velocityY = 0;
  /** Exponential damping coefficient (1/s) for inertial pan decay. */
  damping = 8.0;

  private activeFlight: CameraFlightState | null = null;

  constructor(initialPose: Partial<CameraPose> = {}, viewport: Partial<ViewportSize> = {}) {
    this.cx = initialPose.cx ?? 0;
    this.cy = initialPose.cy ?? 0;
    this.zoom = clampZoom(initialPose.zoom ?? 1.0);
    this.viewportWidth = Math.max(1, viewport.width ?? 1280);
    this.viewportHeight = Math.max(1, viewport.height ?? 720);
    this.dpr = Math.max(0.5, viewport.dpr ?? 1);
  }

  getPose(): CameraPose {
    return { cx: this.cx, cy: this.cy, zoom: this.zoom };
  }

  setPose(pose: CameraPose): void {
    this.cancelFlight();
    this.cx = pose.cx;
    this.cy = pose.cy;
    this.zoom = clampZoom(pose.zoom);
  }

  setViewport(width: number, height: number, dpr = this.dpr): void {
    this.viewportWidth = Math.max(1, width);
    this.viewportHeight = Math.max(1, height);
    this.dpr = Math.max(0.5, dpr);
  }

  worldToScreen(wx: number, wy: number): ScreenPoint {
    return {
      x: (wx - this.cx) * this.zoom + this.viewportWidth / 2,
      y: (wy - this.cy) * this.zoom + this.viewportHeight / 2,
    };
  }

  screenToWorld(sx: number, sy: number): WorldPoint {
    return {
      x: (sx - this.viewportWidth / 2) / this.zoom + this.cx,
      y: (sy - this.viewportHeight / 2) / this.zoom + this.cy,
    };
  }

  /**
   * Pan camera by screen-pixel drag delta `(dxScreen, dyScreen)`.
   * Positive drag moves the canvas content right/down (so camera center moves left/up).
   */
  panByScreenDelta(dxScreen: number, dyScreen: number): void {
    this.cancelFlight();
    this.cx -= dxScreen / this.zoom;
    this.cy -= dyScreen / this.zoom;
  }

  /**
   * Set inertial pan velocity from a pointer release velocity (screen px/s).
   */
  setScreenPanVelocity(vxScreenPerSec: number, vyScreenPerSec: number): void {
    this.cancelFlight();
    this.velocityX = -vxScreenPerSec / this.zoom;
    this.velocityY = -vyScreenPerSec / this.zoom;
  }

  /**
   * Advance damped inertial pan by `dtSec` seconds (deterministic step).
   */
  stepInertia(dtSec: number): boolean {
    if (dtSec <= 0 || this.activeFlight) return false;
    const speed = Math.hypot(this.velocityX, this.velocityY);
    if (speed < 1e-2) {
      this.velocityX = 0;
      this.velocityY = 0;
      return false;
    }
    // Exact analytical integral of v(t) = v0 * exp(-k*t) over [0, dt].
    const decay = Math.exp(-this.damping * dtSec);
    const factor = (1 - decay) / this.damping;
    this.cx += this.velocityX * factor;
    this.cy += this.velocityY * factor;
    this.velocityX *= decay;
    this.velocityY *= decay;
    return true;
  }

  /**
   * Zoom to `targetZoom` while preserving the exact world point under
   * `(screenX, screenY)`. Clamps zoom to `[0.05, 4.0]`.
   */
  zoomToPoint(targetZoom: number, screenX: number, screenY: number): void {
    this.cancelFlight();
    const clamped = clampZoom(targetZoom);
    const anchor = this.screenToWorld(screenX, screenY);
    this.zoom = clamped;
    this.cx = anchor.x - (screenX - this.viewportWidth / 2) / clamped;
    this.cy = anchor.y - (screenY - this.viewportHeight / 2) / clamped;
  }

  /**
   * Multiplicative zoom step anchored at `(screenX, screenY)`.
   */
  zoomByFactor(factor: number, screenX: number, screenY: number): void {
    this.zoomToPoint(this.zoom * factor, screenX, screenY);
  }

  /**
   * Compute a pose that fits `bounds` inside the current viewport with
   * `paddingPx` screen-pixel margin, clamped to `[0.05, 4.0]`.
   */
  computeFitPose(bounds: WorldRect, paddingPx = 80): CameraPose {
    const availW = Math.max(1, this.viewportWidth - paddingPx * 2);
    const availH = Math.max(1, this.viewportHeight - paddingPx * 2);
    const w = Math.max(1, bounds.width);
    const h = Math.max(1, bounds.height);
    const zoom = clampZoom(Math.min(availW / w, availH / h));
    return {
      cx: bounds.x + bounds.width / 2,
      cy: bounds.y + bounds.height / 2,
      zoom,
    };
  }

  /**
   * Start a deterministic van Wijk & Nuij smooth flight to `targetPose`.
   */
  flyTo(
    targetPose: CameraPose,
    startTimeMs: number,
    options: {
      durationMs?: number;
      rho?: number;
      easing?: (t: number) => number;
    } = {},
  ): CameraFlightState {
    this.velocityX = 0;
    this.velocityY = 0;
    const path = computeVanWijkNuijPath(
      this.getPose(),
      targetPose,
      this.viewportWidth,
      options.rho ?? DEFAULT_VAN_WIJK_RHO,
    );
    const durationMs = options.durationMs ?? Math.round(path.suggestedDurationSec * 1000);
    const flight: CameraFlightState = {
      path,
      startTimeMs,
      durationMs: Math.max(1, durationMs),
      easing: options.easing ?? easeInOutCubic,
    };
    this.activeFlight = flight;
    return flight;
  }

  cancelFlight(): void {
    this.activeFlight = null;
  }

  isFlying(): boolean {
    return this.activeFlight !== null;
  }

  /**
   * Advance an active smooth flight to `nowMs` (deterministic).
   * Returns `true` if the flight was active on this step.
   */
  stepFlight(nowMs: number): boolean {
    const flight = this.activeFlight;
    if (!flight) return false;

    const rawT = (nowMs - flight.startTimeMs) / flight.durationMs;
    if (rawT >= 1) {
      this.cx = flight.path.to.cx;
      this.cy = flight.path.to.cy;
      this.zoom = flight.path.to.zoom;
      this.activeFlight = null;
      return true;
    }
    const easedT = flight.easing(Math.max(0, rawT));
    const pose = evaluateVanWijkNuijPath(flight.path, easedT);
    this.cx = pose.cx;
    this.cy = pose.cy;
    this.zoom = pose.zoom;
    return true;
  }

  /**
   * Current visible world-space frustum rectangle (optionally inflated by
   * `marginWorld` on all sides).
   */
  getVisibleWorldBounds(marginWorld = 0): WorldRect {
    const halfW = this.viewportWidth / (2 * this.zoom) + marginWorld;
    const halfH = this.viewportHeight / (2 * this.zoom) + marginWorld;
    return {
      x: this.cx - halfW,
      y: this.cy - halfH,
      width: halfW * 2,
      height: halfH * 2,
    };
  }

  /**
   * Frustum-cull panes against the current viewport using either a
   * `SpatialGridIndex` or a direct pane array.
   */
  cullVisiblePanes<T extends PositionedPane>(
    source: SpatialGridIndex<T> | readonly T[],
    marginWorld = 0,
  ): CulledPane<T>[] {
    const frustum = this.getVisibleWorldBounds(marginWorld);
    const visible =
      source instanceof SpatialGridIndex
        ? source.queryRect(frustum)
        : source.filter(pane => rectsIntersect(pane, frustum));

    return visible.map(pane => {
      const screenWidthCss = pane.width * this.zoom;
      return {
        pane,
        screenWidthCss,
        projectedWidthPx: screenWidthCss * this.dpr,
      };
    });
  }
}
