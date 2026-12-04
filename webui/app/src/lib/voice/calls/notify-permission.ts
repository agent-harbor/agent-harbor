/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The permission behind Settings → Calls → "Notify me of calls when this tab
 * is in the background" (specs/WebUI-PRD.md WCALL-AREQ3). System
 * notifications "are asked for only from" that setting, "by that button, as
 * the browsers require": a permission prompt needs the user's own click
 * (https://developer.mozilla.org/docs/Web/API/Notification/requestPermission_static).
 * Once granted, the ring alert (ring-alert.ts) raises a notification for a
 * ring while the page is hidden.
 *
 * The browser's `Notification` is injected, so tests answer the prompt.
 */

import { createSignal, type Accessor } from 'solid-js';

/** What the setting shows: no browser support, asked and refused, not yet on, or on. */
export type NotifyPermissionState = 'unsupported' | 'blocked' | 'off' | 'on';

/** The part of the browser's `Notification` the setting uses. */
export interface NotificationPermissionApi {
  readonly permission: NotificationPermission;
  requestPermission(): Promise<NotificationPermission>;
}

export interface NotifyPermission {
  state: Accessor<NotifyPermissionState>;
  /** Asks the browser, from the button's click; does nothing once granted or blocked. */
  turnOn(): Promise<void>;
}

function stateOf(api: NotificationPermissionApi | undefined): NotifyPermissionState {
  if (!api) return 'unsupported';
  if (api.permission === 'granted') return 'on';
  if (api.permission === 'denied') return 'blocked';
  return 'off';
}

export function createNotifyPermission(
  api: NotificationPermissionApi | undefined,
): NotifyPermission {
  const [state, setState] = createSignal<NotifyPermissionState>(stateOf(api));
  return {
    state,
    async turnOn() {
      if (!api || state() !== 'off') return;
      try {
        await api.requestPermission();
      } catch {
        // A browser with only the callback form; its permission is read below.
      }
      setState(stateOf(api));
    },
  };
}

/** The browser's Notification, when it has one. */
export function browserNotificationApi(): NotificationPermissionApi | undefined {
  return typeof Notification === 'undefined' ? undefined : Notification;
}
