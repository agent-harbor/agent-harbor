/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's motion settings for the app's own renderer windows
 * (specs/Design-System/Design-System.md § Motion, "Other surfaces"): the
 * onboarding wizard and the Health page are drawn on the WebUI's tokens and
 * follow `ui.motion` and `ui.motionSpeed` as the WebUI does.
 *
 * The settings live in the WebUI's `ui.*` store, the main window's
 * `localStorage` (`ah.ui.motion`, `ah.ui.motionSpeed`). The wizard and the
 * Health page are `file://` pages, another origin with another store, so they
 * ask the main process (`ui:motion`), which reads the two keys from the main
 * window's page. Without a WebUI page (the first run, a stopped WebUI) or on
 * any failure the answer is the defaults: `system` (follow the OS) and
 * `normal`.
 */

import {
  DEFAULT_MOTION_SETTING,
  DEFAULT_MOTION_SPEED,
  parseMotionSetting,
  parseMotionSpeed,
  type MotionSetting,
  type MotionSpeed,
} from '@agent-harbor/webui-shared/lib/motion-setting';

/** The keys of the WebUI's `ui.*` store (webui/shared/src/lib/ui-settings.ts). */
export const MOTION_STORAGE_KEYS = {
  motion: 'ah.ui.motion',
  motionSpeed: 'ah.ui.motionSpeed',
} as const;

export interface UiMotion {
  motion: MotionSetting;
  motionSpeed: MotionSpeed;
}

export const DEFAULT_UI_MOTION: UiMotion = {
  motion: DEFAULT_MOTION_SETTING,
  motionSpeed: DEFAULT_MOTION_SPEED,
};

/** The part of a `BrowserWindow` this module uses (a fake in the tests). */
export interface MotionSourceWindow {
  isDestroyed(): boolean;
  webContents: {
    getURL(): string;
    executeJavaScript(code: string): Promise<unknown>;
  };
}

/** The script the main window's page runs: the two stored values, or null each. */
export const READ_MOTION_SCRIPT = `[localStorage.getItem(${JSON.stringify(
  MOTION_STORAGE_KEYS.motion,
)}), localStorage.getItem(${JSON.stringify(MOTION_STORAGE_KEYS.motionSpeed)})]`;

/** The settings from the page's reply; anything else is the defaults. */
export function parseStoredMotion(reply: unknown): UiMotion {
  const [motion, speed] = Array.isArray(reply) ? reply : [];
  return {
    motion: parseMotionSetting(typeof motion === 'string' ? motion : null),
    motionSpeed: parseMotionSpeed(typeof speed === 'string' ? speed : null),
  };
}

/**
 * The WebUI's motion settings as the main window's page holds them; the
 * defaults when there is no window, it shows no WebUI page (the loading page
 * is a `data:` URL), or the page does not answer.
 */
export async function readWebuiMotion(
  window: MotionSourceWindow | null | undefined,
): Promise<UiMotion> {
  if (!window || window.isDestroyed()) return DEFAULT_UI_MOTION;
  const url = window.webContents.getURL();
  if (!/^https?:/.test(url)) return DEFAULT_UI_MOTION;
  try {
    return parseStoredMotion(await window.webContents.executeJavaScript(READ_MOTION_SCRIPT));
  } catch {
    return DEFAULT_UI_MOTION;
  }
}
