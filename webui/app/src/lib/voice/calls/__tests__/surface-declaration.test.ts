/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This tab's surface capabilities from the browser (specs/Voice-Channel.md
 * § Surface capabilities). No mocks: environments as browsers report them.
 */

import { describe, expect, it } from 'vitest';

import { browserSurfaceCapabilities, type SurfaceEnvironment } from '../surface-declaration';

const desktop: SurfaceEnvironment = {
  width: 1440,
  secureContext: true,
  hasGetUserMedia: true,
  maxTouchPoints: 0,
  finePointer: true,
  standalone: false,
  largeScreen: false,
  hidden: false,
};

describe('browserSurfaceCapabilities', () => {
  it('a desktop browser: a desktop screen, a keyboard and a pointer, and a microphone', () => {
    expect(browserSurfaceCapabilities(desktop)).toEqual({
      kind: 'browser',
      mic: true,
      speaker: true,
      screen: 'desktop',
      inputs: ['keyboard', 'pointer'],
    });
  });

  it('below 600 CSS px the screen is small; in large-screen mode it is large', () => {
    expect(browserSurfaceCapabilities({ ...desktop, width: 599 }).screen).toBe('small');
    expect(browserSurfaceCapabilities({ ...desktop, width: 600 }).screen).toBe('desktop');
    expect(browserSurfaceCapabilities({ ...desktop, largeScreen: true }).screen).toBe('large');
  });

  it('no microphone where one cannot be asked for: not a secure context, or no getUserMedia', () => {
    expect(browserSurfaceCapabilities({ ...desktop, secureContext: false }).mic).toBe(false);
    expect(browserSurfaceCapabilities({ ...desktop, hasGetUserMedia: false }).mic).toBe(false);
  });

  it('the installed phone app: a PWA with touch, and no screen while hidden', () => {
    const phone = {
      ...desktop,
      width: 390,
      finePointer: false,
      maxTouchPoints: 5,
      standalone: true,
    };
    expect(browserSurfaceCapabilities(phone)).toEqual({
      kind: 'pwa',
      mic: true,
      speaker: true,
      screen: 'small',
      inputs: ['touch'],
    });
    expect(browserSurfaceCapabilities({ ...phone, hidden: true }).screen).toBe('none');
  });

  it('never says whether the device is shared: only the user does', () => {
    expect('shared' in browserSurfaceCapabilities(desktop)).toBe(false);
  });
});
