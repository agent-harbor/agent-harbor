/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Interactive keyboard & pointer control dispatcher for `@agent-harbor/canvas-replay`
 * (`ICSR-AREQ7`, `ICSR-AREQ9`):
 *   - `Space`: play / pause
 *   - `[` / `]`: step playback speed down / up through presets
 *   - `,` / `.`: step backward / forward by one frame quantum (`Shift+,` / `Shift+.`: prev/next event)
 *   - `f`: smoothly fit camera to all currently active panes
 *   - `0`: smoothly reset camera to full fleet overview
 *   - `1`–`4`: switch spatial layout mode (`milestone_cluster`, `host_grid`, `hierarchy_tree`, `timeline_spiral`)
 *   - `i`: toggle Provenance Inspector drawer for currently locked pane
 *   - Click pane: lock & smoothly follow camera onto pane + open Provenance Inspector
 *   - `Esc`: release camera lock and close inspector drawer
 *   - Drag: pan with inertial velocity; wheel: zoom toward pointer
 */

import type { ReplayManifest, SessionEntry } from '../codec/manifest';
import type { Camera2D, WorldRect } from '../engine/camera';
import type { CanvasReplayScene } from '../engine/scene';
import type { LayoutMode } from '../layout/types';
import { unionWorldRects } from '../playback/choreography';
import type { GlobalTimelineClock } from '../playback/clock';

export const LAYOUT_HOTKEY_MAP: Readonly<Record<string, LayoutMode>> = {
  '1': 'milestone_cluster',
  '2': 'host_grid',
  '3': 'hierarchy_tree',
  '4': 'timeline_spiral',
};

export const LAYOUT_MODE_LABELS: Readonly<Record<LayoutMode, string>> = {
  milestone_cluster: 'Milestone Cluster',
  host_grid: 'Host Grid',
  hierarchy_tree: 'Hierarchy Tree',
  timeline_spiral: 'Timeline Spiral',
};

export type KeyActionName =
  | 'noop'
  | 'toggle_play'
  | 'speed_down'
  | 'speed_up'
  | 'step_frame_back'
  | 'step_frame_forward'
  | 'step_event_back'
  | 'step_event_forward'
  | 'fit_active'
  | 'reset_view'
  | 'switch_layout'
  | 'toggle_inspector'
  | 'release_lock_and_close';

export interface KeyTargetLike {
  readonly tagName?: string;
  readonly isContentEditable?: boolean;
}

export interface KeyEventLike {
  readonly key: string;
  readonly code?: string;
  readonly shiftKey?: boolean;
  readonly ctrlKey?: boolean;
  readonly metaKey?: boolean;
  readonly altKey?: boolean;
  readonly target?: EventTarget | KeyTargetLike | null;
  preventDefault?: () => void;
}

export interface KeyActionResult {
  readonly handled: boolean;
  readonly action: KeyActionName;
  readonly layoutMode?: LayoutMode;
  readonly speed?: number;
  readonly globalTimeMs?: number;
  readonly playing?: boolean;
}

export interface ReplayControlState {
  readonly layoutMode: LayoutMode;
  readonly lockedSessionId: string | null;
  readonly inspectedSessionId: string | null;
  readonly drawerOpen: boolean;
}

export type ReplayControlListener = (state: ReplayControlState) => void;

export interface ReplayControllerOptions {
  readonly clock: GlobalTimelineClock;
  readonly camera: Camera2D;
  readonly manifest: ReplayManifest;
  readonly scene?: CanvasReplayScene;
  readonly initialLayout?: LayoutMode;
  /** Open Provenance Inspector automatically on pane click (default: true). */
  readonly openInspectorOnPaneClick?: boolean;
  /** Default zoom padding (screen px) when fitting panes/overview (default: 80). */
  readonly fitPaddingPx?: number;
  /** Optional custom pane hit-test override (defaults to `scene.hitTestScreen`). */
  readonly hitTestPane?: (
    screenX: number,
    screenY: number,
    globalTimeMs: number,
  ) => SessionEntry | null;
  /** Optional custom pane rect lookup (defaults to `scene.getPaneRect`). */
  readonly getPaneRect?: (sessionId: string) => WorldRect | undefined;
  /** Optional custom full layout bounds lookup (defaults to `scene.getLayoutBounds`). */
  readonly getLayoutBounds?: () => WorldRect;
  /** Callback invoked when layout mode switches (`1`–`4`). */
  readonly onLayoutChange?: (layout: LayoutMode) => void;
}

function isEditableTarget(target: KeyEventLike['target']): boolean {
  if (!target || typeof target !== 'object') return false;
  const t = target as KeyTargetLike;
  if (t.isContentEditable) return true;
  const tag = t.tagName?.toUpperCase();
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
}

/**
 * Headless interactive controller unifying clock, camera flights, layout mode
 * selection, click-to-follow lock, and Provenance Inspector state.
 */
export class ReplayController {
  readonly clock: GlobalTimelineClock;
  readonly camera: Camera2D;
  readonly manifest: ReplayManifest;

  private readonly scene: CanvasReplayScene | undefined;
  private readonly openInspectorOnPaneClick: boolean;
  private readonly fitPaddingPx: number;
  private readonly hitTestPaneFn:
    | ((screenX: number, screenY: number, globalTimeMs: number) => SessionEntry | null)
    | undefined;
  private readonly getPaneRectFn: ((sessionId: string) => WorldRect | undefined) | undefined;
  private readonly getLayoutBoundsFn: (() => WorldRect) | undefined;
  private readonly onLayoutChange: ((layout: LayoutMode) => void) | undefined;

  private layoutMode: LayoutMode;
  private lockedSessionId: string | null = null;
  private inspectedSessionId: string | null = null;
  private drawerOpen = false;
  private readonly listeners = new Set<ReplayControlListener>();

  // Pointer drag tracking state (click vs drag pan + inertial release)
  private pointerDown = false;
  private pointerMoved = false;
  private pointerDownX = 0;
  private pointerDownY = 0;
  private lastPointerX = 0;
  private lastPointerY = 0;
  private lastPointerTimeMs = 0;
  private lastDragVx = 0;
  private lastDragVy = 0;

  constructor(options: ReplayControllerOptions) {
    this.clock = options.clock;
    this.camera = options.camera;
    this.manifest = options.manifest;
    this.scene = options.scene;
    this.layoutMode = options.initialLayout ?? 'milestone_cluster';
    this.openInspectorOnPaneClick = options.openInspectorOnPaneClick ?? true;
    this.fitPaddingPx = options.fitPaddingPx ?? 80;
    this.hitTestPaneFn = options.hitTestPane;
    this.getPaneRectFn = options.getPaneRect;
    this.getLayoutBoundsFn = options.getLayoutBounds;
    this.onLayoutChange = options.onLayoutChange;
  }

  getState(): ReplayControlState {
    return {
      layoutMode: this.layoutMode,
      lockedSessionId: this.lockedSessionId,
      inspectedSessionId: this.inspectedSessionId,
      drawerOpen: this.drawerOpen,
    };
  }

  subscribe(listener: ReplayControlListener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(): void {
    if (this.listeners.size === 0) return;
    const state = this.getState();
    for (const listener of this.listeners) {
      listener(state);
    }
  }

  private resolvePaneRect(sessionId: string): WorldRect | undefined {
    if (this.getPaneRectFn) return this.getPaneRectFn(sessionId);
    return this.scene?.getPaneRect(sessionId);
  }

  private resolveLayoutBounds(): WorldRect {
    if (this.getLayoutBoundsFn) return this.getLayoutBoundsFn();
    return this.scene?.getLayoutBounds() ?? { x: 0, y: 0, width: 720, height: 508 };
  }

  private hitTest(screenX: number, screenY: number): SessionEntry | null {
    const t = this.clock.getTimeMs();
    if (this.hitTestPaneFn) return this.hitTestPaneFn(screenX, screenY, t);
    return this.scene?.hitTestScreen(screenX, screenY, t) ?? null;
  }

  /** Switch spatial layout mode (`1`–`4`). */
  setLayoutMode(mode: LayoutMode): void {
    if (this.layoutMode === mode) return;
    this.layoutMode = mode;
    this.onLayoutChange?.(mode);
    this.emit();
  }

  /** Smoothly fly camera to fit all panes active at the current global timestamp (`f`). */
  fitActivePanes(nowMs = Date.now()): void {
    this.lockedSessionId = null;
    const t = this.clock.getTimeMs();
    const activeRects: WorldRect[] = [];
    for (const session of this.manifest.sessions) {
      if (t >= session.started_at_ms && t <= session.ended_at_ms) {
        const rect = this.resolvePaneRect(session.session_id);
        if (rect) activeRects.push(rect);
      }
    }
    const targetBounds = unionWorldRects(activeRects) ?? this.resolveLayoutBounds();
    const pose = this.camera.computeFitPose(targetBounds, this.fitPaddingPx);
    this.camera.flyTo(pose, nowMs);
    this.emit();
  }

  /** Smoothly reset camera to full fleet overview (`0`). */
  resetView(nowMs = Date.now()): void {
    this.lockedSessionId = null;
    const bounds = this.resolveLayoutBounds();
    const pose = this.camera.computeFitPose(bounds, this.fitPaddingPx);
    this.camera.flyTo(pose, nowMs);
    this.emit();
  }

  /**
   * Lock & smoothly follow camera onto `sessionId` (and optionally open the
   * Provenance Inspector drawer).
   */
  focusAndInspectSession(
    sessionId: string,
    options: {
      openDrawer?: boolean;
      nowMs?: number;
      paddingPx?: number;
      /** Lock & fly camera onto the pane (default: `true`). Set `false` for explicit URL-hash camera poses. */
      lockCamera?: boolean;
    } = {},
  ): boolean {
    const session = this.manifest.sessions.find(s => s.session_id === sessionId);
    if (!session) return false;

    const lockCamera = options.lockCamera ?? true;
    if (lockCamera) {
      const nowMs = options.nowMs ?? Date.now();
      const rect = this.resolvePaneRect(sessionId);
      if (rect) {
        const pose = this.camera.computeFitPose(rect, options.paddingPx ?? 64);
        this.camera.flyTo(pose, nowMs);
      }
      this.lockedSessionId = sessionId;
    } else {
      this.lockedSessionId = null;
    }

    const shouldOpen = options.openDrawer ?? this.openInspectorOnPaneClick;
    if (shouldOpen) {
      this.inspectedSessionId = sessionId;
      this.drawerOpen = true;
    }
    this.emit();
    return true;
  }

  /** Toggle Provenance Inspector drawer for the currently locked/inspected pane (`i`). */
  toggleInspector(): boolean {
    if (this.drawerOpen) {
      this.drawerOpen = false;
      this.emit();
      return false;
    }
    const targetId = this.lockedSessionId ?? this.inspectedSessionId;
    if (!targetId) return false;
    this.inspectedSessionId = targetId;
    this.drawerOpen = true;
    this.emit();
    return true;
  }

  /** Close Provenance Inspector drawer without releasing camera lock. */
  closeInspector(): void {
    if (!this.drawerOpen) return;
    this.drawerOpen = false;
    this.emit();
  }

  /** Release camera lock and close Provenance Inspector drawer (`Esc`). */
  releaseLockAndClose(): void {
    const changed =
      this.lockedSessionId !== null || this.drawerOpen || this.inspectedSessionId !== null;
    this.lockedSessionId = null;
    this.inspectedSessionId = null;
    this.drawerOpen = false;
    this.camera.cancelFlight();
    if (changed) {
      this.emit();
    }
  }

  /** Keep locked camera centered on its target pane if layout changed. */
  updateFollowCamera(nowMs: number): void {
    if (!this.lockedSessionId || this.pointerDown || this.camera.isFlying()) return;
    const rect = this.resolvePaneRect(this.lockedSessionId);
    if (!rect) return;
    const targetCx = rect.x + rect.width / 2;
    const targetCy = rect.y + rect.height / 2;
    const dist = Math.hypot(this.camera.cx - targetCx, this.camera.cy - targetCy);
    if (dist > 1) {
      this.camera.flyTo({ cx: targetCx, cy: targetCy, zoom: this.camera.zoom }, nowMs, {
        durationMs: 250,
      });
    }
  }

  /**
   * Handle a keyboard event per `ICSR-AREQ7`.
   * Ignores shortcuts when typing inside editable inputs (except `Escape`).
   */
  handleKeyDown(ev: KeyEventLike, nowMs = Date.now()): KeyActionResult {
    if (ev.ctrlKey || ev.metaKey || ev.altKey) {
      return { handled: false, action: 'noop' };
    }

    if (ev.key === 'Escape') {
      ev.preventDefault?.();
      this.releaseLockAndClose();
      return { handled: true, action: 'release_lock_and_close' };
    }

    if (isEditableTarget(ev.target)) {
      return { handled: false, action: 'noop' };
    }

    // Space: play / pause
    if (ev.key === ' ' || ev.code === 'Space') {
      ev.preventDefault?.();
      const playing = this.clock.togglePlay();
      return { handled: true, action: 'toggle_play', playing };
    }

    // [ / ]: step playback speed down / up
    if (ev.key === '[') {
      ev.preventDefault?.();
      const speed = this.clock.stepSpeedDown();
      return { handled: true, action: 'speed_down', speed };
    }
    if (ev.key === ']') {
      ev.preventDefault?.();
      const speed = this.clock.stepSpeedUp();
      return { handled: true, action: 'speed_up', speed };
    }

    // , / . (or < / > with Shift): frame step or event step
    if (ev.key === ',' || (ev.key === '<' && ev.shiftKey)) {
      ev.preventDefault?.();
      if (ev.shiftKey || ev.key === '<') {
        const ts = this.clock.stepEventBackward();
        return {
          handled: true,
          action: 'step_event_back',
          globalTimeMs: ts ?? this.clock.getTimeMs(),
        };
      }
      const globalTimeMs = this.clock.stepFrameBackward();
      return { handled: true, action: 'step_frame_back', globalTimeMs, playing: false };
    }
    if (ev.key === '.' || (ev.key === '>' && ev.shiftKey)) {
      ev.preventDefault?.();
      if (ev.shiftKey || ev.key === '>') {
        const ts = this.clock.stepEventForward();
        return {
          handled: true,
          action: 'step_event_forward',
          globalTimeMs: ts ?? this.clock.getTimeMs(),
        };
      }
      const globalTimeMs = this.clock.stepFrameForward();
      return { handled: true, action: 'step_frame_forward', globalTimeMs, playing: false };
    }

    // f: fit active panes
    if (ev.key === 'f' || ev.key === 'F') {
      ev.preventDefault?.();
      this.fitActivePanes(nowMs);
      return { handled: true, action: 'fit_active' };
    }

    // 0: reset camera to full fleet overview
    if (ev.key === '0') {
      ev.preventDefault?.();
      this.resetView(nowMs);
      return { handled: true, action: 'reset_view' };
    }

    // 1-4: switch spatial layout
    const layout = LAYOUT_HOTKEY_MAP[ev.key];
    if (layout) {
      ev.preventDefault?.();
      this.setLayoutMode(layout);
      return { handled: true, action: 'switch_layout', layoutMode: layout };
    }

    // i: toggle Provenance Inspector drawer while locked onto a pane
    if (ev.key === 'i' || ev.key === 'I') {
      ev.preventDefault?.();
      this.toggleInspector();
      return { handled: true, action: 'toggle_inspector' };
    }

    return { handled: false, action: 'noop' };
  }

  // -------------------------------------------------------------------------
  // Pointer Interaction (Pan, Inertial Release, Wheel Zoom, Click-to-Inspect)
  // -------------------------------------------------------------------------

  handlePointerDown(screenX: number, screenY: number, nowMs = Date.now()): void {
    this.pointerDown = true;
    this.pointerMoved = false;
    this.pointerDownX = screenX;
    this.pointerDownY = screenY;
    this.lastPointerX = screenX;
    this.lastPointerY = screenY;
    this.lastPointerTimeMs = nowMs;
    this.lastDragVx = 0;
    this.lastDragVy = 0;
    this.camera.velocityX = 0;
    this.camera.velocityY = 0;
  }

  handlePointerMove(screenX: number, screenY: number, nowMs = Date.now()): void {
    if (!this.pointerDown) return;
    const totalDrag = Math.hypot(screenX - this.pointerDownX, screenY - this.pointerDownY);
    if (!this.pointerMoved && totalDrag > 4) {
      this.pointerMoved = true;
      if (this.lockedSessionId !== null) {
        this.lockedSessionId = null;
        this.emit();
      }
    }
    if (this.pointerMoved) {
      const dx = screenX - this.lastPointerX;
      const dy = screenY - this.lastPointerY;
      const dtSec = Math.max(0.001, (nowMs - this.lastPointerTimeMs) / 1000);
      this.camera.panByScreenDelta(dx, dy);
      this.lastDragVx = dx / dtSec;
      this.lastDragVy = dy / dtSec;
    }
    this.lastPointerX = screenX;
    this.lastPointerY = screenY;
    this.lastPointerTimeMs = nowMs;
  }

  /**
   * Complete a pointer gesture. If movement stayed within the click threshold,
   * hit-tests the pane at `(screenX, screenY)` and locks/inspects it.
   */
  handlePointerUp(screenX: number, screenY: number, nowMs = Date.now()): SessionEntry | null {
    if (!this.pointerDown) return null;
    this.pointerDown = false;

    if (this.pointerMoved) {
      const sinceLastMoveMs = nowMs - this.lastPointerTimeMs;
      if (sinceLastMoveMs < 80) {
        this.camera.setScreenPanVelocity(this.lastDragVx, this.lastDragVy);
      }
      return null;
    }

    return this.handleCanvasClick(screenX, screenY, nowMs);
  }

  /** Direct click hit-test handler (panes lock-follow + open Provenance Inspector). */
  handleCanvasClick(screenX: number, screenY: number, nowMs = Date.now()): SessionEntry | null {
    const hit = this.hitTest(screenX, screenY);
    if (!hit) return null;
    this.focusAndInspectSession(hit.session_id, { nowMs });
    return hit;
  }

  /** Wheel / pinch zoom anchored at `(screenX, screenY)`. */
  handleWheel(deltaY: number, screenX: number, screenY: number): void {
    const factor = Math.exp(-deltaY * 0.0015);
    this.camera.zoomByFactor(factor, screenX, screenY);
  }
}

/**
 * Attach DOM keyboard and pointer listeners to `window` and `canvas`, returning
 * a teardown function that removes all listeners cleanly.
 */
export function attachKeyboardAndPointerBindings(
  targetWindow: Window,
  canvas: HTMLElement,
  controller: ReplayController,
): () => void {
  const onKeyDown = (ev: KeyboardEvent): void => {
    controller.handleKeyDown(ev, performance.now());
  };

  const getLocalCoords = (ev: PointerEvent | WheelEvent): { x: number; y: number } => {
    const rect = canvas.getBoundingClientRect();
    return { x: ev.clientX - rect.left, y: ev.clientY - rect.top };
  };

  const onPointerDown = (ev: PointerEvent): void => {
    if (ev.button !== 0) return;
    const { x, y } = getLocalCoords(ev);
    canvas.setPointerCapture?.(ev.pointerId);
    controller.handlePointerDown(x, y, performance.now());
  };

  const onPointerMove = (ev: PointerEvent): void => {
    const { x, y } = getLocalCoords(ev);
    controller.handlePointerMove(x, y, performance.now());
  };

  const onPointerUp = (ev: PointerEvent): void => {
    const { x, y } = getLocalCoords(ev);
    controller.handlePointerUp(x, y, performance.now());
  };

  const onWheel = (ev: WheelEvent): void => {
    ev.preventDefault();
    const { x, y } = getLocalCoords(ev);
    controller.handleWheel(ev.deltaY, x, y);
  };

  targetWindow.addEventListener('keydown', onKeyDown);
  canvas.addEventListener('pointerdown', onPointerDown);
  canvas.addEventListener('pointermove', onPointerMove);
  canvas.addEventListener('pointerup', onPointerUp);
  canvas.addEventListener('pointercancel', onPointerUp);
  canvas.addEventListener('wheel', onWheel, { passive: false });

  return () => {
    targetWindow.removeEventListener('keydown', onKeyDown);
    canvas.removeEventListener('pointerdown', onPointerDown);
    canvas.removeEventListener('pointermove', onPointerMove);
    canvas.removeEventListener('pointerup', onPointerUp);
    canvas.removeEventListener('pointercancel', onPointerUp);
    canvas.removeEventListener('wheel', onWheel);
  };
}
