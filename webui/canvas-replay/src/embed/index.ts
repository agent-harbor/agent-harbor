/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Standalone zero-backend static embed API for `@agent-harbor/canvas-replay`
 * (`ICSR-AREQ10`):
 *   - ES module `mountCanvasReplay(el, opts)` returning a disposable handle
 *   - Web Component custom element `<ah-canvas-replay manifest-url="..." ...>`
 *   - Bidirectional URL-hash deep-linking (`#t=&session=&layout=&zoom=&x=&y=`)
 */

import { ALL_LAYOUT_MODES, type LayoutMode } from '../layout/index';
import type { CanvasReplayControllerApi, CanvasReplayPlayerProps } from './CanvasReplayPlayer';

export type { CanvasReplayControllerApi, CanvasReplayPlayerProps } from './CanvasReplayPlayer';
export {
  globalTimeToHashT,
  parseReplayHash,
  parseStaticQueryParams,
  resolveHashTimeMs,
  serializeReplayHash,
  type ReplayHashState,
  type StaticQueryParams,
} from './url-hash';

export type MountCanvasReplayOptions = CanvasReplayPlayerProps;

export interface CanvasReplayHandle {
  /** Resolves with the live controller API once the initial frame paints. */
  readonly ready: Promise<CanvasReplayControllerApi>;
  /** Synchronously returns the live controller API if already ready, else `null`. */
  getApi(): CanvasReplayControllerApi | null;
  /** Unmount the player, release WebGL/Canvas resources, and detach listeners. */
  dispose(): void;
}

/**
 * Mount an interactive `@agent-harbor/canvas-replay` player inside `containerEl`.
 * Works with zero backend runtime dependencies against any static HTTP host or
 * authenticated Agent Harbor REST endpoint.
 *
 * Dynamically loads the SolidJS DOM player module so importing `@agent-harbor/canvas-replay/embed`
 * remains strictly SSR-safe in Node/server runtimes (`ICSR-AREQ10`).
 */
export function mountCanvasReplay(
  containerEl: HTMLElement,
  options: MountCanvasReplayOptions,
): CanvasReplayHandle {
  let api: CanvasReplayControllerApi | null = null;
  let disposeSolid: (() => void) | null = null;
  let disposed = false;
  let settled = false;
  let resolveReady!: (ctrl: CanvasReplayControllerApi) => void;
  let rejectReady!: (err: Error) => void;

  const ready = new Promise<CanvasReplayControllerApi>((resolve, reject) => {
    resolveReady = resolve;
    rejectReady = reject;
  });

  void Promise.all([import('solid-js/web'), import('./CanvasReplayPlayer')])
    .then(([solidWeb, playerMod]) => {
      if (disposed) return;
      disposeSolid = solidWeb.render(
        () =>
          playerMod.CanvasReplayPlayer({
            ...options,
            onReady: ctrl => {
              api = ctrl;
              if (!settled) {
                settled = true;
                resolveReady(ctrl);
              }
              options.onReady?.(ctrl);
            },
            onError: err => {
              if (!settled) {
                settled = true;
                rejectReady(err);
              }
              options.onError?.(err);
            },
          }),
        containerEl,
      );
    })
    .catch(err => {
      if (disposed) return;
      const error = err instanceof Error ? err : new Error(String(err));
      if (!settled) {
        settled = true;
        rejectReady(error);
      }
      options.onError?.(error);
    });

  return {
    ready,
    getApi: () => api,
    dispose: () => {
      disposed = true;
      disposeSolid?.();
      disposeSolid = null;
      api = null;
    },
  };
}

function parseBooleanAttr(val: string | null, defaultValue: boolean): boolean {
  if (val === null) return defaultValue;
  const trimmed = val.trim().toLowerCase();
  if (trimmed === '' || trimmed === 'true' || trimmed === '1') return true;
  if (trimmed === 'false' || trimmed === '0') return false;
  return defaultValue;
}

function parseLayoutAttr(val: string | null): LayoutMode | undefined {
  if (!val) return undefined;
  const trimmed = val.trim();
  return (ALL_LAYOUT_MODES as readonly string[]).includes(trimmed)
    ? (trimmed as LayoutMode)
    : undefined;
}

const SsrFallbackElement = function SsrFallbackElement() {
  // No-op constructor for SSR/Node runtimes where HTMLElement is absent.
} as unknown as typeof HTMLElement;

const BaseHTMLElement: typeof HTMLElement =
  typeof HTMLElement !== 'undefined' ? HTMLElement : SsrFallbackElement;

/**
 * Custom element `<ah-canvas-replay>` for drop-in HTML embeds (GRIP Show HN,
 * `docs.agent-harbor.com`, blog posts, and static bundles).
 *
 * Supported attributes:
 *   - `manifest-url`: URL to `replay-manifest.json` or `.ahrc` bundle
 *   - `ahrc-url`: Explicit URL to a single-file `.ahrc` container
 *   - `choreography-url`: Optional URL to `choreography.json` / `.yaml`
 *   - `layout`: `milestone_cluster` | `host_grid` | `hierarchy_tree` | `timeline_spiral`
 *   - `ended-mode`: `tombstone` | `fade`
 *   - `autoplay`: boolean attribute (`true` / `false`)
 *   - `loop`: boolean attribute (`true` / `false`)
 *   - `sync-hash`: boolean attribute (default `true`)
 *   - `allow-download-ahr`: boolean attribute (default `true`)
 *   - `renderer`: `webgl2` | `canvas2d`
 */
export class AhCanvasReplayElement extends BaseHTMLElement {
  static readonly observedAttributes = [
    'manifest-url',
    'ahrc-url',
    'choreography-url',
    'layout',
    'ended-mode',
    'autoplay',
    'loop',
    'sync-hash',
    'allow-download-ahr',
    'renderer',
  ] as const;

  private handle: CanvasReplayHandle | null = null;
  private mountEl: HTMLDivElement | null = null;

  get api(): CanvasReplayControllerApi | null {
    return this.handle?.getApi() ?? null;
  }

  get ready(): Promise<CanvasReplayControllerApi> | null {
    return this.handle?.ready ?? null;
  }

  connectedCallback(): void {
    if (!this.style.display) {
      this.style.display = 'block';
    }
    if (!this.style.width) {
      this.style.width = '100%';
    }
    if (!this.style.height) {
      this.style.height = '100%';
    }
    this.remount();
  }

  disconnectedCallback(): void {
    this.unmount();
  }

  attributeChangedCallback(_name: string, oldValue: string | null, newValue: string | null): void {
    if (oldValue === newValue || !this.isConnected) return;
    this.remount();
  }

  private unmount(): void {
    this.handle?.dispose();
    this.handle = null;
    if (this.mountEl) {
      this.mountEl.remove();
      this.mountEl = null;
    }
  }

  private remount(): void {
    this.unmount();
    const manifestUrl = this.getAttribute('manifest-url')?.trim() || undefined;
    const ahrcUrl = this.getAttribute('ahrc-url')?.trim() || undefined;
    if (!manifestUrl && !ahrcUrl) {
      return;
    }

    const mountEl = document.createElement('div');
    mountEl.style.width = '100%';
    mountEl.style.height = '100%';
    this.appendChild(mountEl);
    this.mountEl = mountEl;

    const choreographyUrl = this.getAttribute('choreography-url')?.trim() || undefined;
    const initialLayout = parseLayoutAttr(this.getAttribute('layout'));
    const endedAttr = this.getAttribute('ended-mode')?.trim();
    const endedMode = endedAttr === 'fade' || endedAttr === 'tombstone' ? endedAttr : undefined;
    const autoplay = parseBooleanAttr(this.getAttribute('autoplay'), false);
    const loop = parseBooleanAttr(this.getAttribute('loop'), false);
    const syncHash = parseBooleanAttr(this.getAttribute('sync-hash'), true);
    const allowDownloadAhr = parseBooleanAttr(this.getAttribute('allow-download-ahr'), true);
    const preferCanvas2D = this.getAttribute('renderer')?.trim() === 'canvas2d';

    this.handle = mountCanvasReplay(mountEl, {
      ...(manifestUrl ? { manifestUrl } : {}),
      ...(ahrcUrl ? { ahrcUrl } : {}),
      ...(choreographyUrl ? { choreographyUrl } : {}),
      ...(initialLayout ? { initialLayout } : {}),
      ...(endedMode ? { endedMode } : {}),
      autoplay,
      loop,
      syncHash,
      allowDownloadAhr,
      preferCanvas2D,
      onReady: ctrl => {
        this.dispatchEvent(new CustomEvent('ah-replay-ready', { detail: ctrl, bubbles: true }));
      },
      onError: err => {
        this.dispatchEvent(new CustomEvent('ah-replay-error', { detail: err, bubbles: true }));
      },
    });
  }
}

/**
 * Register the `<ah-canvas-replay>` custom element in `window.customElements`
 * (idempotent & SSR-safe).
 */
export function registerCanvasReplayElement(tagName = 'ah-canvas-replay'): void {
  if (typeof customElements === 'undefined') return;
  if (!customElements.get(tagName)) {
    customElements.define(tagName, AhCanvasReplayElement);
  }
}

// Auto-register in browser runtimes when the embed module is loaded directly.
if (typeof window !== 'undefined' && typeof customElements !== 'undefined') {
  registerCanvasReplayElement();
}
