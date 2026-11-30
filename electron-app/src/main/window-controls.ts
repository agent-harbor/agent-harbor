/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The main window's title bar and OS window controls (Agent-Harbor-GUI.md
 * § Window Management; WebUI-Design-Brief WUI-SH-9).
 *
 * "Can we implement similar handling in Electron for the OS Windows chrome on
 * all operating systems (in other words, we draw the entire window, but we
 * leave room for the window control buttons and we let the desktop system to
 * draw them?)" (the operator, 2026-11-24)
 *
 * On every OS the window has no title bar and enables the Window Controls
 * Overlay (`titleBarOverlay`), which draws the controls over the WebUI and
 * tells the WebUI where they are (`navigator.windowControlsOverlay`):
 *   - macOS: `hiddenInset`; macOS draws the traffic lights at
 *     TRAFFIC_LIGHT_POSITION. No overlay height: Electron then reports the
 *     lights' container (the position as margins around them, 86 x 64 px),
 *     whose centre is the lights' centre.
 *   - Windows: `hidden`; Windows-style minimize / maximize / close at the
 *     top-right, OVERLAY_HEIGHT tall, on the theme's bar colours.
 *   - Linux: `hidden`; Electron (not the desktop) draws its own three buttons
 *     at the top-right, OVERLAY_HEIGHT tall, on the theme's bar colours.
 * The WebUI reports its theme's bar colours (`window:title-bar-colors`) and
 * the main process repaints the overlay with them (Windows, Linux).
 *
 * The `gui.windowFrame` setting picks the frame: `auto` (the default),
 * `overlay` or `native` (the OS title bar and controls, nothing drawn over
 * the WebUI). `auto` is the overlay, except on a Linux tiling window manager
 * (Hyprland, sway, i3, ...), where window buttons have no use and the native
 * frame leaves the window to the compositor (no buttons, or the WM's own
 * title bar).
 */

import type { BrowserWindowConstructorOptions, TitleBarOverlay } from 'electron';

/** The `gui.windowFrame` setting. */
export type WindowFrameSetting = 'auto' | 'overlay' | 'native';
export const WINDOW_FRAME_SETTINGS: readonly WindowFrameSetting[] = ['auto', 'overlay', 'native'];

/** The frame the window gets. */
export type WindowFrame = 'overlay' | 'native';

/**
 * Where macOS draws the traffic lights over the WebUI: the cluster's top-left
 * corner, in px from the window's top-left. y = 25 centres the 14 px button
 * frames (12 px lights) on y = 32, the centre of the WebUI top bar's control
 * row (a 10 px edge strip and a 44 px row); x = 16 puts the lights' centres at
 * 23, 43 and 63. Electron reports the free titlebar area from x = 86 (the
 * cluster ends at 70, plus the 16 px margin) and 64 px tall (14 + 2 x 25), so
 * the WebUI's inset and axis follow from the overlay (webui/app/src/lib/
 * window-controls.ts), and its Storybook simulation repeats these numbers
 * (webui/app/src/stories/window-controls-simulation.tsx): change them together.
 */
export const TRAFFIC_LIGHT_POSITION = { x: 16, y: 25 } as const;

/**
 * The overlay's height on Windows and Linux: the WebUI top bar's height
 * (a 10 px edge strip and a 44 px row), so the buttons span the bar.
 */
export const OVERLAY_HEIGHT = 54;

/** The overlay's colours. */
export interface TitleBarColors {
  color: string;
  symbolColor: string;
}

/**
 * The colours before the WebUI reports its theme: the loading page's
 * background (loading-page.ts) and the dark theme's secondary text.
 */
export const DEFAULT_TITLE_BAR_COLORS: TitleBarColors = {
  color: '#05070d',
  symbolColor: '#abaab1',
};

/** The channel on which the WebUI reports its theme's bar colours. */
export const TITLE_BAR_COLORS_CHANNEL = 'window:title-bar-colors';

/**
 * Linux tiling window managers and compositors, by their XDG desktop name
 * (lower case). They tile windows, so minimize / maximize buttons have no
 * use, and most draw no title bars.
 */
export const TILING_DESKTOPS = [
  'hyprland',
  'sway',
  'i3',
  'niri',
  'river',
  'bspwm',
  'awesome',
  'dwm',
  'qtile',
  'xmonad',
  'herbstluftwm',
  'leftwm',
  'spectrwm',
  'wmii',
  'ratpoison',
  'exwm',
] as const;

/** Environment variables only a tiling compositor sets. */
const TILING_SOCKET_VARIABLES = [
  'HYPRLAND_INSTANCE_SIGNATURE',
  'SWAYSOCK',
  'I3SOCK',
  'NIRI_SOCKET',
];

/** True when the Linux session runs under a tiling window manager. */
export function isTilingDesktop(env: Readonly<Record<string, string | undefined>>): boolean {
  if (TILING_SOCKET_VARIABLES.some(name => env[name])) return true;
  const names = [env.XDG_CURRENT_DESKTOP, env.XDG_SESSION_DESKTOP, env.DESKTOP_SESSION]
    .filter((v): v is string => typeof v === 'string')
    .flatMap(v => v.split(':'))
    .map(v => v.trim().toLowerCase());
  return names.some(name => (TILING_DESKTOPS as readonly string[]).includes(name));
}

/** A stored `gui.windowFrame` value, or `auto` for anything else. */
export function parseWindowFrameSetting(value: unknown): WindowFrameSetting {
  return (WINDOW_FRAME_SETTINGS as readonly unknown[]).includes(value)
    ? (value as WindowFrameSetting)
    : 'auto';
}

/** The frame the main window gets on `platform` under `setting`. */
export function resolveWindowFrame(
  platform: NodeJS.Platform,
  setting: WindowFrameSetting,
  env: Readonly<Record<string, string | undefined>>,
): WindowFrame {
  if (setting !== 'auto') return setting;
  if (platform === 'linux' && isTilingDesktop(env)) return 'native';
  return 'overlay';
}

/** True when the platform's overlay takes colours (`setTitleBarOverlay`: Windows, Linux). */
export function overlayTakesColors(platform: NodeJS.Platform): boolean {
  return platform === 'win32' || platform === 'linux';
}

/** The title-bar part of the main window's options. */
export function windowChromeOptions(
  platform: NodeJS.Platform,
  frame: WindowFrame,
  colors: TitleBarColors = DEFAULT_TITLE_BAR_COLORS,
): Pick<
  BrowserWindowConstructorOptions,
  'titleBarStyle' | 'titleBarOverlay' | 'trafficLightPosition'
> {
  if (frame === 'native') return { titleBarStyle: 'default' };
  if (platform === 'darwin') {
    return {
      titleBarStyle: 'hiddenInset',
      trafficLightPosition: { ...TRAFFIC_LIGHT_POSITION },
      titleBarOverlay: true,
    };
  }
  const overlay: TitleBarOverlay = { ...colors, height: OVERLAY_HEIGHT };
  return { titleBarStyle: 'hidden', titleBarOverlay: overlay };
}

const HEX_COLOR = /^#[0-9a-f]{6}$/i;

/** The WebUI's report, if it is two `#rrggbb` colours (anything else is ignored). */
export function parseTitleBarColors(value: unknown): TitleBarColors | null {
  if (!value || typeof value !== 'object') return null;
  const { color, symbolColor } = value as Record<string, unknown>;
  if (typeof color !== 'string' || typeof symbolColor !== 'string') return null;
  if (!HEX_COLOR.test(color) || !HEX_COLOR.test(symbolColor)) return null;
  return { color: color.toLowerCase(), symbolColor: symbolColor.toLowerCase() };
}
