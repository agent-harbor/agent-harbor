/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import {
  applyWindowControls,
  reportTitleBarColors,
  setWindowControlsGeometry,
  toHexColor,
  watchWindowControls,
  windowControlsGeometry,
  type TitlebarAreaRect,
  type WindowControlsOverlayLike,
} from '../window-controls';
import {
  createSimulatedOverlay,
  simulatedTitlebarAreaRect,
} from '../../stories/window-controls-simulation';

/** A settable overlay, as `navigator.windowControlsOverlay` behaves. */
function fakeOverlay(rect: TitlebarAreaRect | null) {
  const target = new EventTarget();
  const overlay = {
    visible: rect !== null,
    rect,
    getTitlebarAreaRect: () => overlay.rect ?? { x: 0, y: 0, width: 0, height: 0 },
    addEventListener: (type: string, l: () => void) => target.addEventListener(type, l),
    removeEventListener: (type: string, l: () => void) => target.removeEventListener(type, l),
    change(next: TitlebarAreaRect | null) {
      overlay.rect = next;
      overlay.visible = next !== null;
      target.dispatchEvent(new Event('geometrychange'));
    },
  };
  return overlay satisfies WindowControlsOverlayLike;
}

function vars(root: HTMLElement) {
  return {
    side: root.getAttribute('data-window-controls'),
    start: root.style.getPropertyValue('--window-controls-inset-start'),
    end: root.style.getPropertyValue('--window-controls-inset-end'),
    centerY: root.style.getPropertyValue('--window-controls-center-y'),
    height: root.style.getPropertyValue('--window-titlebar-height'),
  };
}

describe('window controls geometry → safe area (WUI-SH-9)', () => {
  it('macOS: the lights at the start, centred on the top bar row', () => {
    expect(windowControlsGeometry({ x: 86, y: 0, width: 1114, height: 64 }, 1200)).toEqual({
      side: 'start',
      insetStart: 86,
      insetEnd: 0,
      centerY: 32,
      titlebarHeight: 64,
    });
  });

  it('Windows and Linux: the buttons at the end, as tall as the bar', () => {
    expect(windowControlsGeometry({ x: 0, y: 0, width: 1062, height: 54 }, 1200)).toEqual({
      side: 'end',
      insetStart: 0,
      insetEnd: 138,
      centerY: 27,
      titlebarHeight: 54,
    });
    // Electron 41 on Linux (measured: X11 and Wayland): 3 x 32 px.
    expect(windowControlsGeometry({ x: 0, y: 0, width: 804, height: 54 }, 900)?.insetEnd).toBe(96);
  });

  it('controls at the start on Linux, and on both sides', () => {
    expect(windowControlsGeometry({ x: 96, y: 0, width: 1104, height: 54 }, 1200)?.side).toBe(
      'start',
    );
    expect(windowControlsGeometry({ x: 60, y: 0, width: 1000, height: 40 }, 1200)).toMatchObject({
      side: 'both',
      insetStart: 60,
      insetEnd: 140,
    });
  });

  it('no controls: no overlay, an empty rect (full screen), a full-width rect', () => {
    expect(windowControlsGeometry(null, 1200)).toBeNull();
    expect(windowControlsGeometry({ x: 0, y: 0, width: 0, height: 0 }, 1200)).toBeNull();
    expect(windowControlsGeometry({ x: 0, y: 0, width: 1280, height: 54 }, 1280)).toBeNull();
  });

  it('rounds fractional rects (zoom, high-DPI) to whole CSS px', () => {
    expect(windowControlsGeometry({ x: 0, y: 0, width: 1061.6, height: 54 }, 1200)?.insetEnd).toBe(
      138,
    );
  });

  it('sets and clears the mark and the variables on a scope', () => {
    const root = document.createElement('div');
    setWindowControlsGeometry(
      windowControlsGeometry({ x: 0, y: 0, width: 1062, height: 54 }, 1200),
      root,
    );
    expect(vars(root)).toEqual({
      side: 'end',
      start: '0px',
      end: '138px',
      centerY: '27px',
      height: '54px',
    });
    setWindowControlsGeometry(null, root);
    expect(vars(root)).toEqual({ side: null, start: '', end: '', centerY: '', height: '' });
  });

  it('follows geometrychange and full screen; ignores an invisible overlay', () => {
    const root = document.createElement('div');
    const overlay = fakeOverlay({ x: 0, y: 0, width: 1062, height: 54 });
    let fullScreen: ((v: boolean) => void) | undefined;
    const stop = watchWindowControls({
      overlay,
      scope: root,
      windowWidth: () => 1200,
      onFullScreenChange: l => {
        fullScreen = l;
        return () => {};
      },
    });
    expect(vars(root).end).toBe('138px');
    overlay.change({ x: 96, y: 0, width: 1104, height: 54 });
    expect(vars(root)).toMatchObject({ side: 'start', start: '96px', end: '0px' });
    fullScreen?.(true);
    expect(vars(root).side).toBeNull();
    fullScreen?.(false);
    expect(vars(root).side).toBe('start');
    overlay.change(null);
    expect(vars(root).side).toBeNull();
    overlay.change({ x: 0, y: 0, width: 1062, height: 54 });
    stop();
    expect(vars(root).side).toBeNull();
    overlay.change({ x: 0, y: 0, width: 1062, height: 54 });
    expect(vars(root).side).toBeNull();
  });

  it('leaves a browser (no overlay, or one not shown) unmarked', () => {
    const root = document.createElement('html');
    applyWindowControls(undefined, undefined, root);
    applyWindowControls({}, fakeOverlay(null), root);
    expect(root.getAttribute('data-window-controls')).toBeNull();
  });

  it('the Storybook simulation reports the same rects the app gets', () => {
    expect(simulatedTitlebarAreaRect('macos', 1200)).toEqual({
      x: 86,
      y: 0,
      width: 1114,
      height: 64,
    });
    expect(simulatedTitlebarAreaRect('linux-right', 900)).toEqual({
      x: 0,
      y: 0,
      width: 804,
      height: 54,
    });
    const root = document.createElement('div');
    let width = 1200;
    const overlay = createSimulatedOverlay('windows', () => width);
    watchWindowControls({ overlay, scope: root, windowWidth: () => width });
    expect(vars(root).end).toBe('138px');
    width = 800;
    overlay.notify();
    expect(vars(root).end).toBe('138px');
  });
});

describe('window controls overlay colours', () => {
  it('normalises CSS colours to #rrggbb', () => {
    expect(toHexColor(' #111A2E ')).toBe('#111a2e');
    expect(toHexColor('#abc')).toBe('#aabbcc');
    expect(toHexColor('rgb(17, 26, 46)')).toBe('#111a2e');
    expect(toHexColor('rgba(255 255 255 / 0.5)')).toBe('#ffffff');
  });

  it('reports the theme tokens, again only when they change', () => {
    const root = document.createElement('div');
    document.body.append(root);
    root.style.setProperty('--surface-chrome', '#111a2e');
    root.style.setProperty('--text-secondary', '#abaab1');
    const report = vi.fn();
    const stop = reportTitleBarColors(report, root);
    expect(report).toHaveBeenLastCalledWith({ color: '#111a2e', symbolColor: '#abaab1' });
    root.style.setProperty('--surface-chrome', '#ffffff');
    root.style.setProperty('--text-secondary', '#4b5563');
    root.setAttribute('data-theme', 'light');
    return new Promise<void>(resolve =>
      setTimeout(() => {
        expect(report).toHaveBeenLastCalledWith({ color: '#ffffff', symbolColor: '#4b5563' });
        root.setAttribute('data-theme', 'light2');
        setTimeout(() => {
          expect(report).toHaveBeenCalledTimes(2);
          stop();
          root.remove();
          resolve();
        }, 0);
      }, 0),
    );
  });
});
