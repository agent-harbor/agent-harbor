/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This tab's surface capabilities, read from the browser
 * (specs/Voice-Channel.md § Surface capabilities): "The WebUI fills in the
 * surface from the browser: `screen = "small"` below 600 CSS px wide,
 * `"desktop"` otherwise, and `"large"` in large-screen mode; `mic` from
 * whether a microphone can be asked for." The installed phone app (the PWA)
 * declares `small`, `touch`, `mic` and `speaker`, and reports `screen =
 * "none"` while its page is hidden.
 *
 * `shared` is never read from the browser: only the user says a device is
 * shared, and a declaration that leaves it out keeps what the user said.
 */

import type { VoiceSurfaceCapabilities } from '@agent-harbor/rest-client';

/** What the browser tells about this tab. */
export interface SurfaceEnvironment {
  /** The viewport's width in CSS px. */
  width: number;
  /** Whether the page is a secure context (`getUserMedia` needs one). */
  secureContext: boolean;
  /** Whether `navigator.mediaDevices.getUserMedia` exists. */
  hasGetUserMedia: boolean;
  /** `navigator.maxTouchPoints`. */
  maxTouchPoints: number;
  /** Whether the primary pointer is fine (`(pointer: fine)`): a mouse or a trackpad. */
  finePointer: boolean;
  /** Whether the page runs as the installed app (`(display-mode: standalone)`). */
  standalone: boolean;
  /** Whether large-screen mode is on (WCALL-AREQ9). */
  largeScreen: boolean;
  /** Whether the page is hidden (`document.visibilityState`). */
  hidden: boolean;
}

/** The capabilities this tab declares. */
export function browserSurfaceCapabilities(env: SurfaceEnvironment): VoiceSurfaceCapabilities {
  const inputs: NonNullable<VoiceSurfaceCapabilities['inputs']> = [];
  if (env.finePointer) inputs.push('keyboard', 'pointer');
  if (env.maxTouchPoints > 0) inputs.push('touch');
  const screen =
    env.standalone && env.hidden
      ? 'none'
      : env.largeScreen
        ? 'large'
        : env.width < 600
          ? 'small'
          : 'desktop';
  return {
    kind: env.standalone ? 'pwa' : 'browser',
    mic: env.secureContext && env.hasGetUserMedia,
    speaker: true,
    screen,
    inputs,
  };
}

/** The browser's environment, or `undefined` where there is no window (server rendering). */
export function readBrowserEnvironment(largeScreen = false): SurfaceEnvironment | undefined {
  if (typeof window === 'undefined') return undefined;
  const matches = (query: string) => {
    try {
      return window.matchMedia?.(query).matches ?? false;
    } catch {
      return false;
    }
  };
  return {
    width: window.innerWidth,
    secureContext: window.isSecureContext,
    hasGetUserMedia: typeof navigator.mediaDevices?.getUserMedia === 'function',
    maxTouchPoints: navigator.maxTouchPoints ?? 0,
    finePointer: matches('(pointer: fine)'),
    standalone: matches('(display-mode: standalone)'),
    largeScreen,
    hidden: document.visibilityState === 'hidden',
  };
}
