/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for showWhenFirstReady (window-show.ts).
 *
 * Mock justification: the window is a small EventEmitter-backed fake with
 * BrowserWindow's event names. A real BrowserWindow needs a running Electron
 * main process and a display, and the defect this guards against (Wayland
 * never painting a hidden window, so `ready-to-show` never fires) cannot be
 * produced on demand by one. The fake lets each event order be driven
 * exactly. The packaged GUI is exercised for real by
 * tests/linux_appimage_background_smoke.py, which requires its window to map
 * on a private Sway desktop.
 */

import { test, expect } from '@playwright/test';
import { EventEmitter } from 'events';
import { showWhenFirstReady, type ShowableWindow } from '../window-show';

class FakeWindow extends EventEmitter implements ShowableWindow {
  shows = 0;
  visible = false;
  destroyed = false;
  webContents = new EventEmitter();
  isDestroyed(): boolean {
    return this.destroyed;
  }
  isVisible(): boolean {
    return this.visible;
  }
  show(): void {
    this.shows += 1;
    this.visible = true;
  }
}

test('shows on ready-to-show where the hidden window paints', () => {
  const window = new FakeWindow();
  showWhenFirstReady(window);
  window.emit('ready-to-show');
  window.webContents.emit('did-finish-load');
  expect(window.shows).toBe(1);
});

test('shows when the first load finishes although ready-to-show never fires (Wayland)', () => {
  const window = new FakeWindow();
  showWhenFirstReady(window);
  expect(window.shows).toBe(0);
  window.webContents.emit('did-finish-load');
  expect(window.shows).toBe(1);
});

test('shows when the first load fails, so an unreachable page is not invisible', () => {
  const window = new FakeWindow();
  showWhenFirstReady(window);
  window.webContents.emit('did-fail-load');
  expect(window.shows).toBe(1);
});

test('shows once only, and never re-shows a window hidden later', () => {
  const window = new FakeWindow();
  showWhenFirstReady(window);
  window.webContents.emit('did-finish-load');
  window.visible = false; // e.g. the toggle-window shortcut hid it
  window.emit('ready-to-show');
  window.webContents.emit('did-fail-load');
  expect(window.shows).toBe(1);
  expect(window.visible).toBe(false);
});

test('does not touch a destroyed window', () => {
  const window = new FakeWindow();
  showWhenFirstReady(window);
  window.destroyed = true;
  window.webContents.emit('did-finish-load');
  expect(window.shows).toBe(0);
});
