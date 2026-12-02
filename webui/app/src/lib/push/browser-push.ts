/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser's side of this device's Web Push (specs/Phone-PWA.md § Push):
 * the Notification permission and the service worker's PushManager
 * (https://www.w3.org/TR/push-api/), and the device id the browser keeps.
 */

import type { BrowserSubscription, PushBrowser } from './push-devices';

/** Local-storage key of this browser's device id. */
export const DEVICE_ID_KEY = 'ah.push.device-id';

/**
 * This browser's device id: random, kept in its storage so a re-subscription
 * is the same device to the hub. Without storage it lasts for the page.
 */
export function browserDeviceId(
  storage: Pick<Storage, 'getItem' | 'setItem'> | undefined = globalThis.localStorage,
  newId: () => string = () => crypto.randomUUID(),
): () => string {
  let cached: string | undefined;
  return () => {
    if (cached) return cached;
    try {
      cached = storage?.getItem(DEVICE_ID_KEY) ?? undefined;
      if (!cached) {
        cached = newId();
        storage?.setItem(DEVICE_ID_KEY, cached);
      }
    } catch {
      cached ??= newId();
    }
    return cached;
  };
}

/**
 * A base64url string as bytes (the VAPID key `PushManager.subscribe` takes),
 * over a plain ArrayBuffer, which `applicationServerKey` requires.
 */
export function base64UrlToBytes(value: string): Uint8Array<ArrayBuffer> {
  const base64 = value.replace(/-/g, '+').replace(/_/g, '/');
  const padded = base64 + '='.repeat((4 - (base64.length % 4)) % 4);
  const binary = atob(padded);
  const bytes = new Uint8Array(new ArrayBuffer(binary.length));
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(0 + i);
  return bytes;
}

function fromSubscription(subscription: PushSubscription): BrowserSubscription {
  const json = subscription.toJSON();
  return {
    endpoint: subscription.endpoint,
    keys: { p256dh: json.keys?.['p256dh'] ?? '', auth: json.keys?.['auth'] ?? '' },
  };
}

/** The live browser. */
export function createBrowserPush(): PushBrowser {
  const ready = () => navigator.serviceWorker.ready;
  return {
    supported: () =>
      typeof navigator !== 'undefined' &&
      'serviceWorker' in navigator &&
      typeof globalThis.PushManager !== 'undefined' &&
      typeof globalThis.Notification !== 'undefined',
    permission: () => Notification.permission,
    requestPermission: () => Notification.requestPermission(),
    async subscription() {
      const existing = await (await ready()).pushManager.getSubscription();
      return existing ? fromSubscription(existing) : null;
    },
    async subscribe(vapidKey) {
      const subscription = await (
        await ready()
      ).pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: base64UrlToBytes(vapidKey),
      });
      return fromSubscription(subscription);
    },
    async unsubscribe() {
      const existing = await (await ready()).pushManager.getSubscription();
      await existing?.unsubscribe();
    },
  };
}
