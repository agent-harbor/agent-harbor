/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Zero-backend interactive SolidJS Infinite-Canvas Multi-Session Replay player
 * powering both standalone static embeds (`<ah-canvas-replay>` /
 * `mountCanvasReplay` for GRIP Show HN & `docs.agent-harbor.com`) and the
 * authenticated Agent Harbor WebUI `/replay/canvas` route (`ICSR-AREQ9`,
 * `ICSR-AREQ10`).
 */

import { Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import type { TerminalCellGrid } from '../codec/ahcf';
import type { ReplayManifest, SessionEntry } from '../codec/manifest';
import { ChunkLoader, type FetchLike } from '../data/chunk-loader';
import { Camera2D } from '../engine/camera';
import type { EndedMode } from '../engine/lifecycle';
import { CanvasReplayScene } from '../engine/scene';
import type { LayoutMode } from '../layout/types';
import {
  ChoreographyEngine,
  createSceneCameraTargetResolver,
  type ActiveCaptionState,
  type HudConfig,
} from '../playback/choreography';
import { GlobalTimelineClock, type ClockSnapshot } from '../playback/clock';
import { createSceneRenderer } from '../render/webgl2-renderer';
import type { SceneRenderer } from '../render/canvas2d-renderer';
import { CaptionOverlay } from '../ui/CaptionOverlay';
import { ProvenanceDrawer } from '../ui/ProvenanceDrawer';
import { TimelineScrubber } from '../ui/TimelineScrubber';
import {
  ReplayController,
  attachKeyboardAndPointerBindings,
  type ReplayControlState,
} from '../ui/controls';
import { buildProvenanceSnapshot, type BuildProvenanceOptions } from '../ui/provenance-drawer';
import {
  globalTimeToHashT,
  parseReplayHash,
  resolveHashTimeMs,
  serializeReplayHash,
  type ReplayHashState,
} from './url-hash';

export interface CanvasReplayControllerApi {
  seek(globalTimeMs: number): void;
  play(): void;
  pause(): void;
  togglePlay(): boolean;
  setSpeed(speed: number): void;
  setLayout(layout: LayoutMode): void;
  selectSession(sessionId: string | null, openDrawer?: boolean): void;
  fitActive(): void;
  resetView(): void;
  getState(): ReplayHashState;
  getManifest(): ReplayManifest | null;
  getFirstPaintMs(): number | null;
}

export interface CanvasReplayPlayerProps {
  /** URL to `replay-manifest.json`, REST `/manifest`, or a `.ahrc` file. */
  manifestUrl?: string | undefined;
  /** Explicit URL to a single-file `.ahrc` container (HTTP `Range` streaming). */
  ahrcUrl?: string | undefined;
  /** Pre-constructed `ChunkLoader` instance (takes precedence over URLs). */
  loader?: ChunkLoader | undefined;
  /** Optional URL to a `choreography.json` or `choreography.yaml` script. */
  choreographyUrl?: string | undefined;
  /** Initial spatial layout mode (default: `'milestone_cluster'`). */
  initialLayout?: LayoutMode | undefined;
  /** Behavior for completed sessions after linger (`'tombstone'` | `'fade'`). */
  endedMode?: EndedMode | undefined;
  /** Start playing automatically after initial paint (default: `false`). */
  autoplay?: boolean | undefined;
  /** Loop playback upon reaching `end_ms` (default: `false`). */
  loop?: boolean | undefined;
  /** Enable bidirectional URL-hash deep-linking `#t=&session=&layout=&zoom=&x=&y=` (default: `true`). */
  syncHash?: boolean | undefined;
  /** Allow raw `.ahr` download links in Provenance Inspector (default: `true`). */
  allowDownloadAhr?: boolean | undefined;
  /** Prefer Canvas2D fallback renderer instead of WebGL2 (default: `false`). */
  preferCanvas2D?: boolean | undefined;
  /** Custom `fetch` implementation (e.g. authenticated WebUI fetch or test mock). */
  fetchImpl?: FetchLike | undefined;
  /** Optional raw `.ahr` download URL resolver. */
  resolveAhrUrl?: ((session: SessionEntry) => string | null) | undefined;
  /** Optional Agent Harbor WebUI Task Details URL resolver (e.g. `/tasks/${session.session_id}`). */
  resolveTaskDetailsUrl?: ((session: SessionEntry) => string | null) | undefined;
  /** Optional custom commit link resolver. */
  resolveCommitUrl?: BuildProvenanceOptions['resolveCommitUrl'] | undefined;
  /** Callback fired once initial frame has rendered. */
  onReady?: ((api: CanvasReplayControllerApi) => void) | undefined;
  /** Callback fired if bundle hydration fails. */
  onError?: ((error: Error) => void) | undefined;
  /** Callback fired when shareable URL-hash state updates. */
  onStateChange?: ((state: ReplayHashState) => void) | undefined;
}

const DEFAULT_HUD_CONFIG: HudConfig = {
  show_clock: true,
  show_speed_badge: true,
  show_fleet_counters: true,
  show_scrubber: true,
};

export function CanvasReplayPlayer(props: CanvasReplayPlayerProps): JSX.Element {
  let rootRef: HTMLDivElement | undefined;
  let canvasRef: HTMLCanvasElement | undefined;

  const [loading, setLoading] = createSignal(true);
  const [errorMessage, setErrorMessage] = createSignal<string | null>(null);
  const [manifest, setManifest] = createSignal<ReplayManifest | null>(null);
  const [clockSnapshot, setClockSnapshot] = createSignal<ClockSnapshot | null>(null);
  const [controlState, setControlState] = createSignal<ReplayControlState>({
    layoutMode: props.initialLayout ?? 'milestone_cluster',
    lockedSessionId: null,
    inspectedSessionId: null,
    drawerOpen: false,
  });
  const [inspectedGrid, setInspectedGrid] = createSignal<TerminalCellGrid | null>(null);
  const [activeCaptions, setActiveCaptions] = createSignal<readonly ActiveCaptionState[]>([]);
  const [hudConfig, setHudConfig] = createSignal<HudConfig>(DEFAULT_HUD_CONFIG);
  const [firstPaintMs, setFirstPaintMs] = createSignal<number | null>(null);
  const [navFirstPaintMs, setNavFirstPaintMs] = createSignal<number | null>(null);
  const [ready, setReady] = createSignal(false);

  // Runtime mutable handles populated on client mount
  let activeLoader: ChunkLoader | null = null;
  let ownedLoader = false;
  let activeScene: CanvasReplayScene | null = null;
  let activeClock: GlobalTimelineClock | null = null;
  let activeController: ReplayController | null = null;
  let activeCamera: Camera2D | null = null;
  let lastSerializedHash = '';
  let lastHashWriteWallMs = 0;
  let applyingExternalHash = false;
  let gridFetchSeq = 0;

  const buildHashState = (): ReplayHashState => {
    const m = manifest();
    const clk = activeClock;
    const ctrl = activeController;
    const cam = activeCamera;
    if (!m || !clk || !ctrl || !cam) return {};
    const cState = ctrl.getState();
    const session = cState.inspectedSessionId ?? cState.lockedSessionId ?? undefined;
    return {
      t: globalTimeToHashT(clk.getTimeMs(), m.time_range),
      ...(session ? { session } : {}),
      layout: cState.layoutMode,
      zoom: cam.zoom,
      x: cam.cx,
      y: cam.cy,
    };
  };

  const syncHashToWindow = (force = false): void => {
    const state = buildHashState();
    if (state.t === undefined) return;
    props.onStateChange?.(state);

    if (props.syncHash === false || applyingExternalHash || typeof window === 'undefined') {
      return;
    }
    const now = performance.now();
    if (!force && now - lastHashWriteWallMs < 150) return;
    const nextHash = serializeReplayHash(state);
    if (!nextHash || nextHash === lastSerializedHash) return;

    lastSerializedHash = nextHash;
    lastHashWriteWallMs = now;
    try {
      const nextUrl = `${window.location.pathname}${window.location.search}${nextHash}`;
      window.history.replaceState(window.history.state, '', nextUrl);
    } catch {
      // Ignore History API restrictions in sandboxed/opaque origins.
    }
  };

  const refreshInspectedGrid = (sessionId: string | null, globalTimeMs: number): void => {
    if (!sessionId || !activeLoader) {
      setInspectedGrid(null);
      return;
    }

    // Fast path: reuse grid already decoded on the last Close-LOD frame.
    const lastFrame = activeScene?.getLastFrame();
    if (lastFrame) {
      const match = lastFrame.visiblePanes.find(
        p => p.session.session_id === sessionId && p.cellGrid != null,
      );
      if (match?.cellGrid) {
        setInspectedGrid(match.cellGrid);
        return;
      }
    }

    const session = activeLoader.getSession(sessionId);
    if (!session) {
      setInspectedGrid(null);
      return;
    }
    const effectiveTs = Math.min(
      session.ended_at_ms,
      Math.max(session.started_at_ms, globalTimeMs),
    );
    const seq = ++gridFetchSeq;
    void activeLoader
      .seekSessionClose(sessionId, effectiveTs)
      .then(grid => {
        if (seq === gridFetchSeq) {
          setInspectedGrid(grid);
        }
      })
      .catch(() => {
        if (seq === gridFetchSeq) {
          setInspectedGrid(null);
        }
      });
  };

  const applyHashState = (
    parsed: ReplayHashState,
    scene: CanvasReplayScene,
    clock: GlobalTimelineClock,
    controller: ReplayController,
    camera: Camera2D,
    m: ReplayManifest,
  ): void => {
    applyingExternalHash = true;
    try {
      if (parsed.layout && parsed.layout !== controller.getState().layoutMode) {
        controller.setLayoutMode(parsed.layout);
      }
      if (parsed.t !== undefined) {
        clock.seek(resolveHashTimeMs(parsed.t, m.time_range));
      }
      const hasExplicitCamera =
        parsed.x !== undefined || parsed.y !== undefined || parsed.zoom !== undefined;
      if (parsed.session) {
        const exists = m.sessions.some(s => s.session_id === parsed.session);
        if (exists) {
          controller.focusAndInspectSession(parsed.session, {
            openDrawer: true,
            lockCamera: !hasExplicitCamera,
          });
        }
      }
      if (hasExplicitCamera) {
        camera.cancelFlight();
        const current = camera.getPose();
        camera.setPose({
          cx: parsed.x ?? current.cx,
          cy: parsed.y ?? current.cy,
          zoom: parsed.zoom ?? current.zoom,
        });
      }
      setClockSnapshot(clock.getSnapshot());
      setControlState(controller.getState());
      refreshInspectedGrid(controller.getState().inspectedSessionId, clock.getTimeMs());
      void scene.stepFrame(0, clock.getTimeMs());
    } finally {
      applyingExternalHash = false;
    }
  };

  const provenanceSnapshot = createMemo(() => {
    const m = manifest();
    const ctrl = controlState();
    const clk = clockSnapshot();
    if (!m || !ctrl.drawerOpen || !ctrl.inspectedSessionId || !clk) return null;

    const opts: BuildProvenanceOptions = {
      ...(props.allowDownloadAhr === false
        ? { resolveAhrUrl: () => null }
        : props.resolveAhrUrl
          ? { resolveAhrUrl: props.resolveAhrUrl }
          : {}),
      ...(props.resolveTaskDetailsUrl
        ? { resolveTaskDetailsUrl: props.resolveTaskDetailsUrl }
        : {}),
      ...(props.resolveCommitUrl ? { resolveCommitUrl: props.resolveCommitUrl } : {}),
    };

    const snap = buildProvenanceSnapshot(
      m,
      ctrl.inspectedSessionId,
      clk.globalTimeMs,
      inspectedGrid(),
      opts,
    );
    if (snap && props.allowDownloadAhr === false && snap.integrity.downloadUrl !== null) {
      return {
        ...snap,
        integrity: {
          ...snap.integrity,
          downloadUrl: null,
        },
      };
    }
    return snap;
  });

  onMount(() => {
    let disposed = false;
    let rafId = 0;
    let detachBindings: (() => void) | null = null;
    let resizeObserver: ResizeObserver | null = null;
    let unsubClock: (() => void) | null = null;
    let unsubCtrl: (() => void) | null = null;
    let onWindowResize: (() => void) | null = null;
    let onHashChange: (() => void) | null = null;

    const mountStartWallMs = performance.now();

    const cleanupAll = (): void => {
      disposed = true;
      if (rafId) cancelAnimationFrame(rafId);
      detachBindings?.();
      resizeObserver?.disconnect();
      if (onWindowResize) window.removeEventListener('resize', onWindowResize);
      if (onHashChange) window.removeEventListener('hashchange', onHashChange);
      unsubClock?.();
      unsubCtrl?.();
      activeScene?.dispose();
      if (ownedLoader) {
        activeLoader?.dispose();
      }
      activeScene = null;
      activeLoader = null;
      activeClock = null;
      activeController = null;
      activeCamera = null;
    };

    onCleanup(cleanupAll);

    const bootstrap = async (): Promise<void> => {
      try {
        const fetchImpl: FetchLike = props.fetchImpl ?? globalThis.fetch.bind(globalThis);
        let loader: ChunkLoader;
        if (props.loader) {
          loader = props.loader;
          ownedLoader = false;
        } else if (props.ahrcUrl) {
          loader = await ChunkLoader.fromAhrcUrl(props.ahrcUrl, {
            fetchImpl,
            preloadThroughput: false,
          });
          ownedLoader = true;
        } else if (props.manifestUrl) {
          loader = await ChunkLoader.fromUrl(props.manifestUrl, {
            fetchImpl,
            preloadThroughput: false,
          });
          ownedLoader = true;
        } else {
          throw new Error('CanvasReplayPlayer requires `manifestUrl`, `ahrcUrl`, or `loader`');
        }

        if (disposed) {
          if (ownedLoader) loader.dispose();
          return;
        }

        activeLoader = loader;
        const m = loader.manifest;

        let choreography: ChoreographyEngine | null = null;
        if (props.choreographyUrl) {
          const res = await fetchImpl(props.choreographyUrl, { method: 'GET' });
          if (!res.ok) {
            throw new Error(`HTTP ${res.status} loading choreography '${props.choreographyUrl}'`);
          }
          const text = await res.text();
          choreography = ChoreographyEngine.parse(text, { manifest: m });
          setHudConfig(choreography.document.hud);
        }
        if (disposed) {
          if (ownedLoader) loader.dispose();
          return;
        }

        const containerW = Math.max(320, rootRef?.clientWidth || window.innerWidth || 1280);
        const containerH = Math.max(240, rootRef?.clientHeight || window.innerHeight || 720);
        const dpr = window.devicePixelRatio || 1;

        const hashState =
          props.syncHash !== false && typeof window !== 'undefined'
            ? parseReplayHash(window.location.hash)
            : {};

        const initialLayout: LayoutMode =
          hashState.layout ??
          choreography?.document.initial_layout ??
          props.initialLayout ??
          'milestone_cluster';
        const endedMode: EndedMode =
          choreography?.document.ended_mode ?? props.endedMode ?? 'tombstone';

        const camera = new Camera2D({}, { width: containerW, height: containerH, dpr });
        activeCamera = camera;

        let renderer: SceneRenderer | undefined;
        if (canvasRef) {
          try {
            renderer = createSceneRenderer(canvasRef, {
              preferCanvas2D: props.preferCanvas2D ?? false,
            });
            renderer.resize(containerW, containerH, dpr);
          } catch {
            renderer = undefined;
          }
        }

        const scene = new CanvasReplayScene(loader, {
          camera,
          ...(renderer ? { renderer } : {}),
          layoutMode: initialLayout,
          lifecycleOptions: { endedMode },
          autoFitCamera: true,
        });
        activeScene = scene;

        const initialTimeMs =
          hashState.t !== undefined
            ? resolveHashTimeMs(hashState.t, m.time_range)
            : m.time_range.start_ms;

        const clock = GlobalTimelineClock.fromManifest(m, {
          initialTimeMs,
          playing: props.autoplay ?? false,
          loop: props.loop ?? false,
        });
        activeClock = clock;

        const controller = new ReplayController({
          clock,
          camera,
          manifest: m,
          scene,
          initialLayout,
          onLayoutChange: nextLayout => {
            scene.setLayoutMode(nextLayout);
            camera.flyTo(camera.computeFitPose(scene.getLayoutBounds(), 80), performance.now());
            syncHashToWindow(true);
          },
        });
        activeController = controller;

        const hasExplicitHashCamera =
          hashState.x !== undefined || hashState.y !== undefined || hashState.zoom !== undefined;
        if (hashState.session && m.sessions.some(s => s.session_id === hashState.session)) {
          controller.focusAndInspectSession(hashState.session, {
            openDrawer: true,
            lockCamera: !hasExplicitHashCamera,
          });
          // Snap immediately on deep-link restore rather than waiting for flight animation.
          const paneRect = scene.getPaneRect(hashState.session);
          if (paneRect && !hasExplicitHashCamera) {
            camera.cancelFlight();
            camera.setPose(camera.computeFitPose(paneRect, 64));
          }
        }
        if (hasExplicitHashCamera) {
          camera.cancelFlight();
          const cur = camera.getPose();
          camera.setPose({
            cx: hashState.x ?? cur.cx,
            cy: hashState.y ?? cur.cy,
            zoom: hashState.zoom ?? cur.zoom,
          });
        }

        setManifest(m);
        setClockSnapshot(clock.getSnapshot());
        setControlState(controller.getState());

        unsubClock = clock.subscribe(snap => {
          setClockSnapshot(snap);
          const insp = controller.getState().inspectedSessionId;
          if (insp && controller.getState().drawerOpen) {
            refreshInspectedGrid(insp, snap.globalTimeMs);
          }
          syncHashToWindow(false);
        });

        unsubCtrl = controller.subscribe(st => {
          setControlState(st);
          if (st.drawerOpen && st.inspectedSessionId) {
            refreshInspectedGrid(st.inspectedSessionId, clock.getTimeMs());
          } else if (!st.drawerOpen) {
            setInspectedGrid(null);
          }
          syncHashToWindow(true);
        });

        if (canvasRef) {
          detachBindings = attachKeyboardAndPointerBindings(window, canvasRef, controller);
        }

        const handleResize = (): void => {
          const w = Math.max(1, rootRef?.clientWidth || window.innerWidth || 1280);
          const h = Math.max(1, rootRef?.clientHeight || window.innerHeight || 720);
          const nextDpr = window.devicePixelRatio || 1;
          camera.setViewport(w, h, nextDpr);
          renderer?.resize(w, h, nextDpr);
        };

        if (typeof ResizeObserver !== 'undefined' && rootRef) {
          resizeObserver = new ResizeObserver(() => handleResize());
          resizeObserver.observe(rootRef);
        } else {
          onWindowResize = handleResize;
          window.addEventListener('resize', onWindowResize);
        }

        if (props.syncHash !== false) {
          onHashChange = () => {
            if (window.location.hash === lastSerializedHash) return;
            lastSerializedHash = window.location.hash;
            const next = parseReplayHash(window.location.hash);
            applyHashState(next, scene, clock, controller, camera, m);
          };
          window.addEventListener('hashchange', onHashChange);
        }

        // Initial render step (first meaningful paint).
        await scene.stepFrame(0, clock.getTimeMs());
        renderer?.flush?.();
        if (disposed) return;

        if (controller.getState().drawerOpen && controller.getState().inspectedSessionId) {
          refreshInspectedGrid(controller.getState().inspectedSessionId, clock.getTimeMs());
        }

        const nowPerf = performance.now();
        const elapsedFirstPaint = nowPerf - mountStartWallMs;
        setFirstPaintMs(elapsedFirstPaint);
        setNavFirstPaintMs(nowPerf);
        setLoading(false);
        setReady(true);

        // Hydrate compact Far-LOD throughput heat series asynchronously after first paint
        // so large 250+ session bundles achieve sub-second initial paint over HTTP Range.
        if (ownedLoader) {
          void loader.preloadThroughputSeries().catch(() => undefined);
        }

        const api: CanvasReplayControllerApi = {
          seek: tsMs => {
            clock.seek(tsMs);
            void scene.stepFrame(0, clock.getTimeMs());
            syncHashToWindow(true);
          },
          play: () => clock.play(),
          pause: () => clock.pause(),
          togglePlay: () => clock.togglePlay(),
          setSpeed: speed => {
            clock.setSpeed(speed);
          },
          setLayout: layout => {
            controller.setLayoutMode(layout);
            void scene.stepFrame(0, clock.getTimeMs());
            syncHashToWindow(true);
          },
          selectSession: (sessionId, openDrawer = true) => {
            if (!sessionId) {
              controller.releaseLockAndClose();
            } else {
              controller.focusAndInspectSession(sessionId, { openDrawer });
            }
            syncHashToWindow(true);
          },
          fitActive: () => controller.fitActivePanes(performance.now()),
          resetView: () => controller.resetView(performance.now()),
          getState: () => buildHashState(),
          getManifest: () => manifest(),
          getFirstPaintMs: () => firstPaintMs(),
        };

        props.onReady?.(api);

        // Main interactive render loop
        let frameIdx = 1;
        let lastWallMs = performance.now();
        let stepping = false;
        let choreographyElapsedS = 0;
        const camResolver = choreography ? createSceneCameraTargetResolver(scene) : null;

        const tick = (now: number): void => {
          if (disposed) return;
          const dtMs = Math.min(100, Math.max(0, now - lastWallMs));
          lastWallMs = now;

          const didFly = camera.stepFlight(now);
          const didInertia = camera.stepInertia(dtMs / 1000);

          if (choreography && clock.isPlaying()) {
            choreographyElapsedS += dtMs / 1000;
            if (choreographyElapsedS >= choreography.durationS) {
              if (clock.isLoopEnabled()) {
                choreographyElapsedS = choreographyElapsedS % choreography.durationS;
              } else {
                choreographyElapsedS = choreography.durationS;
                clock.pause();
              }
            }
            const directive = choreography.evaluateFrame(
              choreographyElapsedS,
              camResolver ?? undefined,
            );
            clock.seek(directive.globalTimeMs);
            if (directive.cameraPose) {
              camera.setPose(directive.cameraPose);
            }
            setActiveCaptions(directive.activeCaptions);
          } else {
            clock.tick(dtMs);
            if (choreography) {
              const videoS = choreography.replayMsToVideoTimeS(clock.getTimeMs());
              setActiveCaptions(choreography.evaluateCaptions(videoS));
            }
          }

          controller.updateFollowCamera(now);

          if (didFly || didInertia) {
            syncHashToWindow(false);
          }

          if (!stepping) {
            stepping = true;
            const targetTs = clock.getTimeMs();
            void scene
              .stepFrame(frameIdx++, targetTs)
              .then(res => {
                const inspId = controller.getState().inspectedSessionId;
                if (inspId && controller.getState().drawerOpen) {
                  const found = res.frame.visiblePanes.find(
                    p => p.session.session_id === inspId && p.cellGrid != null,
                  );
                  if (found?.cellGrid) {
                    setInspectedGrid(found.cellGrid);
                  }
                }
              })
              .finally(() => {
                stepping = false;
              });
          }

          rafId = requestAnimationFrame(tick);
        };

        rafId = requestAnimationFrame(tick);
      } catch (err) {
        if (disposed) return;
        const error = err instanceof Error ? err : new Error(String(err));
        setErrorMessage(error.message);
        setLoading(false);
        props.onError?.(error);
      }
    };

    void bootstrap();
  });

  return (
    <div
      ref={rootRef}
      data-testid="ah-canvas-replay-root"
      data-replay-ready={ready() ? 'true' : 'false'}
      data-first-paint-ms={firstPaintMs() !== null ? String(Math.round(firstPaintMs()!)) : ''}
      data-nav-first-paint-ms={
        navFirstPaintMs() !== null ? String(Math.round(navFirstPaintMs()!)) : ''
      }
      style={{
        position: 'relative',
        width: '100%',
        height: '100%',
        'min-height': '360px',
        overflow: 'hidden',
        background: '#090D16',
        color: '#E2E8F0',
        transform: 'translateZ(0)',
      }}
    >
      <canvas
        ref={canvasRef}
        data-testid="ah-canvas-replay-surface"
        style={{
          display: 'block',
          width: '100%',
          height: '100%',
          cursor: 'grab',
          'touch-action': 'none',
        }}
      />

      <Show when={loading()}>
        <div
          data-testid="ah-canvas-replay-loading"
          style={{
            position: 'absolute',
            inset: '0',
            display: 'flex',
            'align-items': 'center',
            'justify-content': 'center',
            background: 'rgba(9, 13, 22, 0.85)',
            'font-family': '"JetBrains Mono", ui-monospace, monospace',
            'font-size': '13px',
            color: '#94A3B8',
            'z-index': '50',
          }}
        >
          Loading replay canvas...
        </div>
      </Show>

      <Show when={errorMessage()}>
        {msg => (
          <div
            role="alert"
            data-testid="ah-canvas-replay-error"
            style={{
              position: 'absolute',
              inset: '0',
              display: 'flex',
              'flex-direction': 'column',
              'align-items': 'center',
              'justify-content': 'center',
              gap: '8px',
              padding: '24px',
              background: 'rgba(9, 13, 22, 0.94)',
              'font-family': '"JetBrains Mono", ui-monospace, monospace',
              'font-size': '13px',
              color: '#FDA4AF',
              'z-index': '50',
            }}
          >
            <strong style={{ color: '#F43F5E' }}>Failed to load canvas replay</strong>
            <span>{msg()}</span>
          </div>
        )}
      </Show>

      <Show when={manifest() && clockSnapshot()}>
        <CaptionOverlay
          manifest={manifest()!}
          globalTimeMs={clockSnapshot()!.globalTimeMs}
          speed={clockSnapshot()!.effectiveSpeed}
          activeCaptions={activeCaptions()}
          hud={hudConfig()}
        />

        <Show when={hudConfig().show_scrubber}>
          <TimelineScrubber
            manifest={manifest()!}
            clock={clockSnapshot()!}
            layoutMode={controlState().layoutMode}
            onTogglePlay={() => activeClock?.togglePlay()}
            onSeek={tsMs => {
              activeClock?.seek(tsMs);
              syncHashToWindow(true);
            }}
            onSetSpeed={speed => activeClock?.setSpeed(speed)}
            onToggleDeadAir={() => activeClock?.toggleCompressDeadAir()}
            onStepFrame={dir => {
              if (dir < 0) activeClock?.stepFrameBackward();
              else activeClock?.stepFrameForward();
              syncHashToWindow(true);
            }}
            onSelectLayout={layout => activeController?.setLayoutMode(layout)}
            onFitActive={() => activeController?.fitActivePanes(performance.now())}
            onResetView={() => activeController?.resetView(performance.now())}
            onSelectPin={pin => {
              if (pin.sessionId) {
                activeController?.focusAndInspectSession(pin.sessionId, { openDrawer: true });
              }
            }}
          />
        </Show>

        <ProvenanceDrawer
          open={controlState().drawerOpen}
          snapshot={provenanceSnapshot()}
          manifestStartMs={manifest()!.time_range.start_ms}
          cellGrid={inspectedGrid()}
          onClose={() => activeController?.releaseLockAndClose()}
          onSeek={tsMs => {
            activeClock?.seek(tsMs);
            syncHashToWindow(true);
          }}
          onSelectSession={sessionId => {
            activeController?.focusAndInspectSession(sessionId, { openDrawer: true });
          }}
        />
      </Show>
    </div>
  );
}
