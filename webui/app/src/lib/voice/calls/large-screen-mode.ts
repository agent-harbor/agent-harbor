/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Large-screen mode's setting (specs/WebUI-PRD.md WCALL-AREQ8, WCALL-AREQ9):
 * Settings → Calls → **Large-screen mode**, on this device. It is kept in the
 * browser's `localStorage` (one device, every tab), and a change reaches the
 * other services of this tab at once (a same-tab event) and the browser's
 * other tabs through the `storage` event. Turning it on or off declares the
 * tab's surface again, `screen = "large"` or what the browser is
 * (Voice-Channel.md → Surface capabilities).
 */

import { createSignal, getOwner, onCleanup, type Accessor } from 'solid-js';

/** The setting's key in the browser's `localStorage`. */
export const LARGE_SCREEN_KEY = 'ah.calls.large-screen';
/** The same-tab event a change sends, so this tab's other services follow it. */
export const LARGE_SCREEN_EVENT = 'ah:calls-large-screen';

export function readLargeScreen(storage: Storage | undefined): boolean {
  try {
    return storage?.getItem(LARGE_SCREEN_KEY) === 'on';
  } catch {
    return false;
  }
}

export interface LargeScreenService {
  enabled: Accessor<boolean>;
  /** Turns the mode on or off on this device, and declares the surface again. */
  set(on: boolean): Promise<void>;
}

export interface LargeScreenOptions {
  storage?: Storage | undefined;
  /** Where a change is announced and heard: the window. */
  events?:
    | Pick<EventTarget, 'addEventListener' | 'removeEventListener' | 'dispatchEvent'>
    | undefined;
  /** Declares the tab's surface for the new setting. */
  declare?: ((on: boolean) => Promise<unknown>) | undefined;
}

export function createLargeScreenService(options: LargeScreenOptions): LargeScreenService {
  const [enabled, setEnabled] = createSignal(readLargeScreen(options.storage));
  const follow = () => setEnabled(readLargeScreen(options.storage));
  options.events?.addEventListener(LARGE_SCREEN_EVENT, follow);
  options.events?.addEventListener('storage', follow);
  if (getOwner()) {
    onCleanup(() => {
      options.events?.removeEventListener(LARGE_SCREEN_EVENT, follow);
      options.events?.removeEventListener('storage', follow);
    });
  }
  return {
    enabled,
    async set(on) {
      try {
        if (on) options.storage?.setItem(LARGE_SCREEN_KEY, 'on');
        else options.storage?.removeItem(LARGE_SCREEN_KEY);
      } catch {
        // Storage refused (a private window): the mode lasts this tab only.
      }
      setEnabled(on);
      options.events?.dispatchEvent(new Event(LARGE_SCREEN_EVENT));
      await options.declare?.(on);
    },
  };
}

/** This browser's storage and window, for a service that only reads the setting. */
export function browserLargeScreenOptions(): LargeScreenOptions {
  if (typeof window === 'undefined') return {};
  let storage: Storage | undefined;
  try {
    storage = window.localStorage;
  } catch {
    storage = undefined;
  }
  return { storage, events: window };
}
