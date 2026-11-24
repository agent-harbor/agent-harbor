/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The window-controls safe area (WebUI-Design-Brief WUI-SH-9; top-bar.md
 * TOP-57..TOP-59; Agent-Harbor-GUI § Window Management).
 *
 * On macOS the Electron main window uses `titleBarStyle: 'hiddenInset'`: there
 * is no native title bar, the WebUI is drawn up to the window's top edge and
 * the OS window controls (the traffic lights) are drawn OVER its top-left
 * corner, at `trafficLightPosition` (electron-app/src/main/index.ts). The
 * WebUI must keep that corner free and provide the window's drag area itself.
 * On Windows and Linux the window has its native frame, so nothing is
 * overlaid and nothing changes.
 *
 * This module runs once at client start (both client entries, before the
 * first render) and marks the document:
 *
 *   <html data-window-controls="macos-inset">
 *
 * app.css keys the safe-area tokens on that attribute
 * (`--window-controls-inset-start`, `--window-controls-center-y`,
 * `--window-titlebar-height`) and the `window-inset:` Tailwind variant; the top
 * bars (`.window-titlebar`) reserve the inset and become the drag area. In a
 * browser the attribute is never set, so the browser is unaffected. Storybook
 * sets the same attribute from its `windowControls` toolbar global to preview
 * the overlay (.storybook/preview.tsx). In full screen macOS hides the lights,
 * so the attribute is removed until the window leaves full screen (the main
 * process reports it through `agentHarborConfig.onFullScreenChange`).
 */

/** The value of `data-window-controls` on the root element. */
export type WindowControlsMode = 'macos-inset';

/** The root element's attribute. */
export const WINDOW_CONTROLS_ATTRIBUTE = 'data-window-controls';

/** What the Electron preload exposes as `window.agentHarborConfig`. */
export interface AgentHarborHostConfig {
  isElectron?: boolean;
  platform?: string;
  apiBaseUrl?: string;
  /**
   * Calls the listener when the window enters or leaves full screen (macOS
   * hides the traffic lights there); returns the unsubscribe function.
   */
  onFullScreenChange?: (listener: (fullScreen: boolean) => void) => () => void;
}

declare global {
  interface Window {
    agentHarborConfig?: AgentHarborHostConfig;
  }
}

/**
 * Which OS window controls overlay the WebUI: `macos-inset` in the Electron
 * app on macOS (hiddenInset title bar), none (`null`) anywhere else.
 */
export function windowControlsMode(
  config: AgentHarborHostConfig | undefined,
): WindowControlsMode | null {
  return config?.isElectron === true && config.platform === 'darwin' ? 'macos-inset' : null;
}

/** Sets (or, with `null`, removes) `data-window-controls` on the root element. */
export function setWindowControlsMode(mode: WindowControlsMode | null, root?: HTMLElement): void {
  const element = root ?? (typeof document === 'undefined' ? undefined : document.documentElement);
  if (!element) return;
  if (mode) element.setAttribute(WINDOW_CONTROLS_ATTRIBUTE, mode);
  else element.removeAttribute(WINDOW_CONTROLS_ATTRIBUTE);
}

/**
 * Marks the document for the host's window controls, and keeps the mark in
 * step with full screen (no traffic lights there, so no safe area). A no-op
 * on the server and in a browser.
 */
export function applyWindowControls(
  config: AgentHarborHostConfig | undefined = typeof window === 'undefined'
    ? undefined
    : window.agentHarborConfig,
  root?: HTMLElement,
): void {
  if (typeof document === 'undefined' && !root) return;
  const mode = windowControlsMode(config);
  if (!mode) return;
  setWindowControlsMode(mode, root);
  config?.onFullScreenChange?.(fullScreen => setWindowControlsMode(fullScreen ? null : mode, root));
}
