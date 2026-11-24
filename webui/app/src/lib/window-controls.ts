/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The window-controls safe area (WebUI-Design-Brief WUI-SH-9; top-bar.md
 * TOP-57..TOP-59; Agent-Harbor-GUI § Window Management).
 *
 * The desktop app draws the whole window and leaves room for the OS window
 * controls ("we draw the entire window, but we leave room for the window
 * control buttons and we let the desktop system to draw them", the operator,
 * 2026-11-24). On every OS the Electron main window has no title bar and
 * enables the Window Controls Overlay (`titleBarOverlay`): macOS draws the
 * traffic lights at the app's `trafficLightPosition`, Windows and Linux draw
 * minimize / maximize / close at the window's top edge. Where the controls
 * are, and how much room they take, comes from ONE source on every OS: the
 * overlay's titlebar area (`navigator.windowControlsOverlay
 * .getTitlebarAreaRect()`, the free part of the title bar, updated with
 * `geometrychange`). Everything left of it and right of it is the controls'.
 *
 * This module turns that rect into the safe-area tokens and marks the
 * document (one code path for every OS; no per-OS values here):
 *
 *   <html data-window-controls="start|end|both"
 *         style="--window-controls-inset-start: 86px; ...">
 *
 *   --window-controls-inset-start  room the controls take at the left edge
 *   --window-controls-inset-end    room the controls take at the right edge
 *   --window-controls-center-y     the controls' vertical centre
 *   --window-titlebar-height       the overlay's height (the blank drag band
 *                                  of a frame without a top bar)
 *
 * app.css keys the drag regions and the `window-inset:` Tailwind variant on
 * the attribute; the top bars (`.window-titlebar`) reserve the insets and are
 * the window's drag area. Without an overlay (a browser, the desktop app with
 * the native frame, full screen) nothing is set and nothing changes.
 *
 * The values are read from the rect, not from the `titlebar-area-*` env()
 * variables, so Storybook and the tests drive the same function with a
 * simulated rect (.storybook/window-controls.tsx), and a scope element other
 * than the root can carry them (a story showing several bars).
 */

/** The value of `data-window-controls`: which edges the controls take. */
export type WindowControlsSide = 'start' | 'end' | 'both';

/** The root element's attribute. */
export const WINDOW_CONTROLS_ATTRIBUTE = 'data-window-controls';

/** The CSS variables this module sets (and removes). */
export const WINDOW_CONTROLS_VARIABLES = {
  insetStart: '--window-controls-inset-start',
  insetEnd: '--window-controls-inset-end',
  centerY: '--window-controls-center-y',
  titlebarHeight: '--window-titlebar-height',
} as const;

/** The overlay's titlebar area, in CSS px from the window's top-left corner. */
export interface TitlebarAreaRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** The safe area the controls need, in CSS px. */
export interface WindowControlsGeometry {
  side: WindowControlsSide;
  insetStart: number;
  insetEnd: number;
  centerY: number;
  titlebarHeight: number;
}

/** The part of `navigator.windowControlsOverlay` this module uses. */
export interface WindowControlsOverlayLike {
  readonly visible: boolean;
  getTitlebarAreaRect(): TitlebarAreaRect;
  addEventListener(type: 'geometrychange', listener: () => void): void;
  removeEventListener(type: 'geometrychange', listener: () => void): void;
}

/** What the Electron preload exposes as `window.agentHarborConfig`. */
export interface AgentHarborHostConfig {
  isElectron?: boolean;
  platform?: string;
  apiBaseUrl?: string;
  /**
   * Calls the listener when the window enters or leaves full screen (every
   * OS hides its window controls there); returns the unsubscribe function.
   */
  onFullScreenChange?: (listener: (fullScreen: boolean) => void) => () => void;
  /**
   * Tells the main process the colours of the bar under the window controls
   * (the overlay's background and symbols on Windows and Linux).
   */
  setTitleBarColors?: (colors: TitleBarColors) => void;
}

/** The overlay's colours: the top bar's background and its icons' colour. */
export interface TitleBarColors {
  color: string;
  symbolColor: string;
}

declare global {
  interface Window {
    agentHarborConfig?: AgentHarborHostConfig;
  }
}

/**
 * The safe area for an overlay whose free titlebar area is `rect` in a window
 * `windowWidth` px wide; `null` when no controls take any room (no overlay, an
 * empty rect in full screen, or a rect spanning the whole width).
 */
export function windowControlsGeometry(
  rect: TitlebarAreaRect | null | undefined,
  windowWidth: number,
): WindowControlsGeometry | null {
  if (!rect || !(rect.width > 0) || !(rect.height > 0)) return null;
  const insetStart = Math.max(0, Math.round(rect.x));
  const insetEnd = Math.max(0, Math.round(windowWidth - rect.x - rect.width));
  if (insetStart === 0 && insetEnd === 0) return null;
  const side: WindowControlsSide =
    insetStart > 0 && insetEnd > 0 ? 'both' : insetStart > 0 ? 'start' : 'end';
  return {
    side,
    insetStart,
    insetEnd,
    centerY: rect.y + rect.height / 2,
    titlebarHeight: Math.round(rect.y + rect.height),
  };
}

function defaultRoot(): HTMLElement | undefined {
  return typeof document === 'undefined' ? undefined : document.documentElement;
}

/**
 * Marks `scope` (the root element by default) with the geometry, or, with
 * `null`, removes the mark and the variables.
 */
export function setWindowControlsGeometry(
  geometry: WindowControlsGeometry | null,
  scope: HTMLElement | undefined = defaultRoot(),
): void {
  if (!scope) return;
  const v = WINDOW_CONTROLS_VARIABLES;
  if (!geometry) {
    scope.removeAttribute(WINDOW_CONTROLS_ATTRIBUTE);
    for (const name of Object.values(v)) scope.style.removeProperty(name);
    return;
  }
  scope.setAttribute(WINDOW_CONTROLS_ATTRIBUTE, geometry.side);
  scope.style.setProperty(v.insetStart, `${geometry.insetStart}px`);
  scope.style.setProperty(v.insetEnd, `${geometry.insetEnd}px`);
  scope.style.setProperty(v.centerY, `${geometry.centerY}px`);
  scope.style.setProperty(v.titlebarHeight, `${geometry.titlebarHeight}px`);
}

export interface WatchWindowControlsOptions {
  overlay: WindowControlsOverlayLike | null | undefined;
  /** The element that carries the mark; the root element by default. */
  scope?: HTMLElement | undefined;
  /** The window's width in CSS px, read at each geometry change. */
  windowWidth: () => number;
  /** Full-screen changes from the host (no controls in full screen). */
  onFullScreenChange?: AgentHarborHostConfig['onFullScreenChange'] | undefined;
}

/**
 * Keeps `scope` marked with the overlay's geometry: now, at every
 * `geometrychange`, and cleared in full screen. Only `geometrychange` moves
 * the insets: a `resize` can arrive before the overlay has laid out again and
 * still carry the old rect (seen with Electron 41 on Linux). Returns the
 * function that stops watching and clears the mark.
 */
export function watchWindowControls(options: WatchWindowControlsOptions): () => void {
  const { overlay, scope, windowWidth } = options;
  let fullScreen = false;
  const update = () => {
    const rect = !fullScreen && overlay?.visible ? overlay.getTitlebarAreaRect() : null;
    setWindowControlsGeometry(windowControlsGeometry(rect, windowWidth()), scope);
  };
  update();
  overlay?.addEventListener('geometrychange', update);
  const stopFullScreen = options.onFullScreenChange?.(next => {
    fullScreen = next;
    update();
  });
  return () => {
    overlay?.removeEventListener('geometrychange', update);
    stopFullScreen?.();
    setWindowControlsGeometry(null, scope);
  };
}

/** The bar's tokens the overlay's colours follow (app.css). */
const TITLE_BAR_COLOR_TOKENS = { color: '--surface-chrome', symbolColor: '--text-secondary' };

/** A CSS colour as `#rrggbb` (the overlay takes no oklch() or var()). */
export function toHexColor(value: string): string | null {
  const trimmed = value.trim();
  if (/^#[0-9a-f]{6}$/i.test(trimmed)) return trimmed.toLowerCase();
  if (/^#[0-9a-f]{3}$/i.test(trimmed)) {
    return `#${[...trimmed.slice(1)].map(c => c + c).join('')}`.toLowerCase();
  }
  const rgb = /^rgba?\(\s*(\d+)[\s,]+(\d+)[\s,]+(\d+)/i.exec(trimmed);
  if (rgb) {
    return `#${rgb
      .slice(1, 4)
      .map(n => Math.min(255, Number(n)).toString(16).padStart(2, '0'))
      .join('')}`;
  }
  // Anything else (a named colour, oklch(), color-mix()): let the browser
  // paint it and read the pixel back.
  if (typeof document === 'undefined') return null;
  try {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const context = canvas.getContext('2d', { willReadFrequently: true });
    if (!context) return null;
    context.fillStyle = trimmed;
    context.fillRect(0, 0, 1, 1);
    const [r, g, b] = context.getImageData(0, 0, 1, 1).data;
    return `#${[r, g, b].map(n => (n ?? 0).toString(16).padStart(2, '0')).join('')}`;
  } catch {
    return null;
  }
}

/** The current theme's overlay colours, read from the root's tokens. */
export function titleBarColors(
  root: HTMLElement | undefined = defaultRoot(),
): TitleBarColors | null {
  if (!root || typeof getComputedStyle === 'undefined') return null;
  const style = getComputedStyle(root);
  const color = toHexColor(style.getPropertyValue(TITLE_BAR_COLOR_TOKENS.color));
  const symbolColor = toHexColor(style.getPropertyValue(TITLE_BAR_COLOR_TOKENS.symbolColor));
  return color && symbolColor ? { color, symbolColor } : null;
}

/**
 * Reports the theme's overlay colours to the host now and whenever the theme
 * changes (the root's `data-theme` / class, or the OS colour scheme).
 */
export function reportTitleBarColors(
  report: (colors: TitleBarColors) => void,
  root: HTMLElement | undefined = defaultRoot(),
): () => void {
  if (!root) return () => {};
  let last = '';
  const send = () => {
    const colors = titleBarColors(root);
    if (!colors) return;
    const key = `${colors.color} ${colors.symbolColor}`;
    if (key === last) return;
    last = key;
    report(colors);
  };
  send();
  const observer =
    typeof MutationObserver === 'undefined' ? null : new MutationObserver(() => send());
  observer?.observe(root, { attributes: true, attributeFilter: ['data-theme', 'class'] });
  const query = globalThis.matchMedia?.('(prefers-color-scheme: light)');
  query?.addEventListener?.('change', send);
  return () => {
    observer?.disconnect();
    query?.removeEventListener?.('change', send);
  };
}

/**
 * Client start (both client entries, before the first render): marks the
 * document for the window's controls overlay and keeps the mark and the
 * overlay's colours in step. A no-op on the server; in a browser there is no
 * visible overlay, so nothing is marked.
 */
export function applyWindowControls(
  config: AgentHarborHostConfig | undefined = typeof window === 'undefined'
    ? undefined
    : window.agentHarborConfig,
  overlay: WindowControlsOverlayLike | null | undefined = typeof navigator === 'undefined'
    ? undefined
    : (navigator as Navigator & { windowControlsOverlay?: WindowControlsOverlayLike })
        .windowControlsOverlay,
  scope?: HTMLElement,
): () => void {
  if (typeof document === 'undefined' && !scope) return () => {};
  const stopWatching = watchWindowControls({
    overlay,
    scope,
    windowWidth: () => (typeof window === 'undefined' ? 0 : window.innerWidth),
    onFullScreenChange: config?.onFullScreenChange,
  });
  const setColors = config?.setTitleBarColors;
  const stopColors = setColors ? reportTitleBarColors(setColors, scope) : () => {};
  return () => {
    stopWatching();
    stopColors();
  };
}
