/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The main window's title bar per platform (Agent-Harbor-GUI.md § Window
 * Management): the window options, the `gui.windowFrame` setting, the Linux
 * tiling-WM fallback and the WebUI's colour report. The module is pure, so it
 * is tested directly.
 */

import { test, expect } from '@playwright/test';

import {
  DEFAULT_TITLE_BAR_COLORS,
  isTilingDesktop,
  OVERLAY_HEIGHT,
  overlayTakesColors,
  parseTitleBarColors,
  parseWindowFrameSetting,
  resolveWindowFrame,
  TRAFFIC_LIGHT_POSITION,
  windowChromeOptions,
} from '../window-controls';
import { LOADING_PAGE_BACKGROUND } from '../loading-page';

const GNOME = { XDG_CURRENT_DESKTOP: 'GNOME', XDG_SESSION_TYPE: 'wayland' };
const HYPRLAND = { XDG_CURRENT_DESKTOP: 'Hyprland', HYPRLAND_INSTANCE_SIGNATURE: 'x' };

test.describe('main window chrome per platform', () => {
  test('macOS: hiddenInset, the lights at their position, the overlay on', () => {
    expect(windowChromeOptions('darwin', 'overlay')).toEqual({
      titleBarStyle: 'hiddenInset',
      trafficLightPosition: TRAFFIC_LIGHT_POSITION,
      titleBarOverlay: true,
    });
    expect(TRAFFIC_LIGHT_POSITION).toEqual({ x: 16, y: 25 });
  });

  test('Windows and Linux: hidden, the overlay as tall as the top bar, on its colours', () => {
    for (const platform of ['win32', 'linux'] as const) {
      expect(
        windowChromeOptions(platform, 'overlay', { color: '#111a2e', symbolColor: '#abaab1' }),
      ).toEqual({
        titleBarStyle: 'hidden',
        titleBarOverlay: { color: '#111a2e', symbolColor: '#abaab1', height: 54 },
      });
    }
    expect(OVERLAY_HEIGHT).toBe(54);
  });

  test('before the WebUI reports, the overlay is the loading page colour', () => {
    expect(DEFAULT_TITLE_BAR_COLORS.color).toBe(LOADING_PAGE_BACKGROUND);
    expect(windowChromeOptions('linux', 'overlay').titleBarOverlay).toEqual({
      ...DEFAULT_TITLE_BAR_COLORS,
      height: 54,
    });
  });

  test('the native frame on any OS', () => {
    for (const platform of ['darwin', 'win32', 'linux'] as const) {
      expect(windowChromeOptions(platform, 'native')).toEqual({ titleBarStyle: 'default' });
    }
  });

  test('only Windows and Linux take overlay colours', () => {
    expect(overlayTakesColors('win32')).toBe(true);
    expect(overlayTakesColors('linux')).toBe(true);
    expect(overlayTakesColors('darwin')).toBe(false);
  });
});

test.describe('the gui.windowFrame setting', () => {
  test('auto is the overlay, except on a Linux tiling WM', () => {
    expect(resolveWindowFrame('darwin', 'auto', HYPRLAND)).toBe('overlay');
    expect(resolveWindowFrame('win32', 'auto', {})).toBe('overlay');
    expect(resolveWindowFrame('linux', 'auto', GNOME)).toBe('overlay');
    expect(resolveWindowFrame('linux', 'auto', {})).toBe('overlay');
    expect(resolveWindowFrame('linux', 'auto', HYPRLAND)).toBe('native');
  });

  test('overlay and native are taken as set', () => {
    expect(resolveWindowFrame('linux', 'overlay', HYPRLAND)).toBe('overlay');
    expect(resolveWindowFrame('win32', 'native', {})).toBe('native');
    expect(resolveWindowFrame('darwin', 'native', {})).toBe('native');
  });

  test('another stored value reads as auto', () => {
    expect(parseWindowFrameSetting('native')).toBe('native');
    expect(parseWindowFrameSetting('overlay')).toBe('overlay');
    expect(parseWindowFrameSetting('frameless')).toBe('auto');
    expect(parseWindowFrameSetting(undefined)).toBe('auto');
    expect(parseWindowFrameSetting(true)).toBe('auto');
  });

  test('tiling WMs, by desktop name or compositor socket', () => {
    expect(isTilingDesktop({ XDG_CURRENT_DESKTOP: 'Hyprland' })).toBe(true);
    expect(isTilingDesktop({ XDG_CURRENT_DESKTOP: 'sway' })).toBe(true);
    expect(isTilingDesktop({ XDG_SESSION_DESKTOP: 'i3' })).toBe(true);
    expect(isTilingDesktop({ DESKTOP_SESSION: 'niri' })).toBe(true);
    expect(isTilingDesktop({ XDG_CURRENT_DESKTOP: 'ubuntu:GNOME' })).toBe(false);
    expect(isTilingDesktop({ XDG_CURRENT_DESKTOP: 'KDE' })).toBe(false);
    expect(isTilingDesktop({ SWAYSOCK: '/run/user/1000/sway-ipc.sock' })).toBe(true);
    expect(isTilingDesktop({})).toBe(false);
  });
});

test.describe('the WebUI colour report', () => {
  test('takes two #rrggbb colours and nothing else', () => {
    expect(parseTitleBarColors({ color: '#111A2E', symbolColor: '#abaab1' })).toEqual({
      color: '#111a2e',
      symbolColor: '#abaab1',
    });
    expect(parseTitleBarColors({ color: 'red', symbolColor: '#abaab1' })).toBeNull();
    expect(parseTitleBarColors({ color: '#111a2e' })).toBeNull();
    expect(parseTitleBarColors('#111a2e')).toBeNull();
    expect(parseTitleBarColors(null)).toBeNull();
  });
});
