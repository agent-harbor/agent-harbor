/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { applyWindowControls, windowControlsMode } from '../window-controls';

describe('window controls safe area (WUI-SH-9)', () => {
  it('is the macOS inset only in the Electron app on macOS', () => {
    expect(windowControlsMode({ isElectron: true, platform: 'darwin' })).toBe('macos-inset');
    expect(windowControlsMode({ isElectron: true, platform: 'win32' })).toBeNull();
    expect(windowControlsMode({ isElectron: true, platform: 'linux' })).toBeNull();
    expect(windowControlsMode({ platform: 'darwin' })).toBeNull();
    expect(windowControlsMode(undefined)).toBeNull();
  });

  it('marks the root element, and drops the mark in full screen', () => {
    const root = document.createElement('html');
    let listener: ((fullScreen: boolean) => void) | undefined;
    applyWindowControls(
      {
        isElectron: true,
        platform: 'darwin',
        onFullScreenChange: l => {
          listener = l;
          return () => {};
        },
      },
      root,
    );
    expect(root.getAttribute('data-window-controls')).toBe('macos-inset');
    listener?.(true);
    expect(root.getAttribute('data-window-controls')).toBeNull();
    listener?.(false);
    expect(root.getAttribute('data-window-controls')).toBe('macos-inset');
  });

  it('leaves a browser (and the Windows/Linux app) unmarked', () => {
    const root = document.createElement('html');
    applyWindowControls(undefined, root);
    applyWindowControls({ isElectron: true, platform: 'win32' }, root);
    expect(root.getAttribute('data-window-controls')).toBeNull();
  });
});
