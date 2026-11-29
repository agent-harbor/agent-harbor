/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's motion settings for the wizard and the Health page
 * (`src/main/ui-motion.ts`; Design-System.md § Motion, "Other surfaces").
 *
 * Mock justification: the main window is a fake with the three members the
 * module uses (`isDestroyed`, `webContents.getURL`, `executeJavaScript`); the
 * fake runs the module's script against a plain object standing in for the
 * page's `localStorage`, so the script itself is exercised. A real window
 * needs a running Electron and WebUI.
 */

import { test, expect } from '@playwright/test';

import {
  DEFAULT_UI_MOTION,
  MOTION_STORAGE_KEYS,
  parseStoredMotion,
  READ_MOTION_SCRIPT,
  readWebuiMotion,
  type MotionSourceWindow,
} from '../ui-motion';

function fakeWindow(
  url: string,
  stored: Record<string, string>,
  opts: { destroyed?: boolean; fails?: boolean } = {},
): MotionSourceWindow {
  const localStorage = { getItem: (key: string) => stored[key] ?? null };
  return {
    isDestroyed: () => opts.destroyed ?? false,
    webContents: {
      getURL: () => url,
      executeJavaScript: async (code: string) => {
        if (opts.fails) throw new Error('the page did not answer');
        return new Function('localStorage', `return ${code};`)(localStorage);
      },
    },
  };
}

test.describe('the WebUI motion settings for the app windows', () => {
  test('the keys are the WebUI store keys', () => {
    expect(MOTION_STORAGE_KEYS).toEqual({
      motion: 'ah.ui.motion',
      motionSpeed: 'ah.ui.motionSpeed',
    });
    expect(READ_MOTION_SCRIPT).toContain('"ah.ui.motion"');
    expect(READ_MOTION_SCRIPT).toContain('"ah.ui.motionSpeed"');
  });

  test("reads the main window's page", async () => {
    const window = fakeWindow('http://127.0.0.1:3001/', {
      'ah.ui.motion': 'off',
      'ah.ui.motionSpeed': 'fast',
    });
    expect(await readWebuiMotion(window)).toEqual({ motion: 'off', motionSpeed: 'fast' });
  });

  test('a page that stores nothing gives the defaults: system and normal', async () => {
    expect(await readWebuiMotion(fakeWindow('https://hub.example/', {}))).toEqual({
      motion: 'system',
      motionSpeed: 'normal',
    });
    expect(DEFAULT_UI_MOTION).toEqual({ motion: 'system', motionSpeed: 'normal' });
  });

  test('no window, a closed one, the loading page or no answer: the defaults', async () => {
    const off = { 'ah.ui.motion': 'off' };
    expect(await readWebuiMotion(null)).toEqual(DEFAULT_UI_MOTION);
    expect(
      await readWebuiMotion(fakeWindow('http://127.0.0.1:3001/', off, { destroyed: true })),
    ).toEqual(DEFAULT_UI_MOTION);
    expect(await readWebuiMotion(fakeWindow('data:text/html,loading', off))).toEqual(
      DEFAULT_UI_MOTION,
    );
    expect(
      await readWebuiMotion(fakeWindow('http://127.0.0.1:3001/', off, { fails: true })),
    ).toEqual(DEFAULT_UI_MOTION);
  });

  test('unknown stored values read as the defaults', () => {
    expect(parseStoredMotion(['sometimes', 'warp'])).toEqual(DEFAULT_UI_MOTION);
    expect(parseStoredMotion('off')).toEqual(DEFAULT_UI_MOTION);
    expect(parseStoredMotion(['on', null])).toEqual({ motion: 'on', motionSpeed: 'normal' });
  });
});
