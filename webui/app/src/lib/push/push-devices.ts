/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * This device's Web Push settings (specs/Phone-PWA.md § Push; PHN-M2): the
 * client of Notification-Routing's push-subscription routes
 * (specs/Notification-Routing.md § Push subscriptions) and the ViewModel of
 * Settings → Notifications → "This device".
 *
 * - Permission is asked only from the user's tap on Turn on, never on load
 *   (iOS allows no other way, https://webkit.org/blog/13878/).
 * - Turning on subscribes with the hub's VAPID public key
 *   (`PushManager.subscribe`, https://www.w3.org/TR/push-api/) and registers
 *   the subscription under an editable device label and a stable device id.
 * - The user's devices are listed, each removable, with a test notification.
 * - A hub without a VAPID key answers its key's route 503: notifications are
 *   not set up there.
 * - A single-user daemon authenticates no user: when it answers that no user is
 *   known, the client names `operator` from then on (Phone-PWA.md § Push).
 */

import { createSignal, type Accessor } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/** The user a single-user daemon's push routes are asked to act for. */
export const SINGLE_USER_NAME = 'operator';

/** A subscription as the hub lists it (keys are never returned). */
export interface PushDevice {
  id: string;
  device_id: string;
  device_label?: string | null;
  platform: string;
  created_at?: string;
  last_success_at?: string | null;
}

/** A subscription as the hub registers it. */
export interface PushRegistration {
  endpoint: string;
  keys: { p256dh: string; auth: string };
  device_id: string;
  device_label: string;
  platform: string;
}

export interface PushApi {
  /** The hub's VAPID public key, or null when the hub has none (503). */
  vapidKey(): Promise<string | null>;
  register(registration: PushRegistration): Promise<string>;
  list(): Promise<PushDevice[]>;
  remove(id: string): Promise<void>;
  /** `accepted`, or `gone` when the push service had dropped the subscription. */
  test(id: string): Promise<string>;
}

export interface PushApiOptions {
  fetch?: typeof fetch;
  /** The hub's origin; empty for the page's own. */
  baseUrl?: string;
}

const ROUTE = '/api/v1/push';

/** Whether a 400 is the single-user daemon's "no user" answer. */
async function isNoUser(response: Response): Promise<boolean> {
  if (response.status !== 400) return false;
  const body = (await response
    .clone()
    .json()
    .catch(() => null)) as { detail?: string } | null;
  return typeof body?.detail === 'string' && body.detail.startsWith('no user');
}

export function createPushApi(options: PushApiOptions = {}): PushApi {
  const doFetch = options.fetch ?? globalThis.fetch.bind(globalThis);
  const base = options.baseUrl ?? '';
  // Named once a single-user daemon asks for it, then on every call.
  let userId: string | undefined;

  async function call(
    method: string,
    path: string,
    body?: Record<string, unknown>,
  ): Promise<Response> {
    // The hub reads a named user from the body of a registration and from the
    // query of every other route (Notification-Routing.md § Push subscriptions).
    const send = () => {
      const query = userId && !body ? `?user_id=${encodeURIComponent(userId)}` : '';
      const payload = body && userId ? { ...body, user_id: userId } : body;
      return doFetch(`${base}${ROUTE}${path}${query}`, {
        method,
        credentials: 'same-origin',
        headers: {
          'X-AH-Requested-With': 'webui',
          ...(payload ? { 'Content-Type': 'application/json' } : {}),
        },
        ...(payload ? { body: JSON.stringify(payload) } : {}),
      });
    };
    let response = await send();
    if (!userId && (await isNoUser(response))) {
      userId = SINGLE_USER_NAME;
      response = await send();
    }
    return response;
  }

  /** The response, or an error `describe` words from its HTTP status. */
  async function ok(response: Response, describe: (status: number) => string): Promise<Response> {
    if (!response.ok) throw new Error(describe(response.status));
    return response;
  }

  return {
    async vapidKey() {
      const response = await doFetch(`${base}${ROUTE}/vapid-public-key`, {
        credentials: 'same-origin',
      });
      if (response.status === 503) return null;
      const body = (await (
        await ok(response, status =>
          format(t({ comment: 'status: the HTTP status code' })`the VAPID key: HTTP ${status}`),
        )
      ).json()) as { key: string };
      return body.key;
    },
    async register(registration) {
      const response = await ok(await call('POST', '/subscriptions', { ...registration }), status =>
        format(
          t({ comment: 'status: the HTTP status code' })`registering this device: HTTP ${status}`,
        ),
      );
      return ((await response.json()) as { id: string }).id;
    },
    async list() {
      const response = await ok(await call('GET', '/subscriptions'), status =>
        format(t({ comment: 'status: the HTTP status code' })`listing devices: HTTP ${status}`),
      );
      return (await response.json()) as PushDevice[];
    },
    async remove(id) {
      await ok(await call('DELETE', `/subscriptions/${encodeURIComponent(id)}`), status =>
        format(t({ comment: 'status: the HTTP status code' })`removing a device: HTTP ${status}`),
      );
    },
    async test(id) {
      const response = await ok(
        await call('POST', `/subscriptions/${encodeURIComponent(id)}/test`),
        status =>
          format(t({ comment: 'status: the HTTP status code' })`sending a test: HTTP ${status}`),
      );
      return ((await response.json()) as { status: string }).status;
    },
  };
}

/** The platform the hub records for this browser. */
export function devicePlatform(userAgent: string, maxTouchPoints: number): string {
  if (/Android/.test(userAgent)) return 'web-android';
  if (/iPhone|iPad|iPod/.test(userAgent) || (/Macintosh/.test(userAgent) && maxTouchPoints > 1)) {
    return 'web-ios';
  }
  return 'web';
}

/** The label a device starts with; the user may change it before turning on. */
export function defaultDeviceLabel(platform: string): string {
  if (platform === 'web-android') return format(t`Android phone`);
  if (platform === 'web-ios') return 'iPhone';
  return format(t`This browser`);
}

/** A browser push subscription's endpoint and keys. */
export interface BrowserSubscription {
  endpoint: string;
  keys: { p256dh: string; auth: string };
}

/** What the ViewModel needs from the browser; injectable for tests. */
export interface PushBrowser {
  supported(): boolean;
  permission(): NotificationPermission;
  requestPermission(): Promise<NotificationPermission>;
  subscription(): Promise<BrowserSubscription | null>;
  subscribe(vapidKey: string): Promise<BrowserSubscription>;
  unsubscribe(): Promise<void>;
}

/**
 * - `loading`: reading the state;
 * - `unsupported`: the browser has no Push API (an iPhone outside the
 *   installed app);
 * - `not-configured`: the hub has no VAPID key;
 * - `blocked`: the user or the browser refused notifications;
 * - `off`: not subscribed;
 * - `on`: subscribed and registered.
 */
export type ThisDeviceState =
  | 'loading'
  | 'unsupported'
  | 'not-configured'
  | 'blocked'
  | 'off'
  | 'on';

export interface ThisDeviceDeps {
  api: PushApi;
  browser: PushBrowser;
  /** This browser's stable device id (kept in its storage). */
  deviceId: () => string;
  platform: string;
}

export interface ThisDeviceVM {
  state: Accessor<ThisDeviceState>;
  label: Accessor<string>;
  setLabel(label: string): void;
  devices: Accessor<PushDevice[]>;
  /** The outcome of the last action, for the page to say. */
  message: Accessor<string | null>;
  busy: Accessor<boolean>;
  load(): Promise<void>;
  turnOn(): Promise<void>;
  turnOff(): Promise<void>;
  sendTest(id: string): Promise<void>;
  removeDevice(id: string): Promise<void>;
}

export function createThisDeviceVM(deps: ThisDeviceDeps): ThisDeviceVM {
  const [state, setState] = createSignal<ThisDeviceState>('loading');
  const [label, setLabel] = createSignal(defaultDeviceLabel(deps.platform));
  const [devices, setDevices] = createSignal<PushDevice[]>([]);
  const [message, setMessage] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  let vapidKey: string | null = null;

  const thisDevice = () => devices().find(d => d.device_id === deps.deviceId());

  // What the page says when an action fails, around the error's own text.
  const loadingFailed = (detail: string) =>
    format(
      t({
        comment: 'detail: why it failed, as the hub or the browser said it',
      })`Loading failed: ${detail}`,
    );
  const turningOnFailed = (detail: string) =>
    format(
      t({
        comment: 'detail: why it failed, as the hub or the browser said it',
      })`Turning on failed: ${detail}`,
    );
  const turningOffFailed = (detail: string) =>
    format(
      t({
        comment: 'detail: why it failed, as the hub or the browser said it',
      })`Turning off failed: ${detail}`,
    );
  const sendingTestFailed = (detail: string) =>
    format(
      t({
        comment: 'detail: why it failed, as the hub or the browser said it',
      })`Sending a test failed: ${detail}`,
    );
  const removingDeviceFailed = (detail: string) =>
    format(
      t({
        comment: 'detail: why it failed, as the hub or the browser said it',
      })`Removing a device failed: ${detail}`,
    );

  async function refresh() {
    setDevices(await deps.api.list());
  }

  /**
   * Run an action, keeping its failure as the message rather than throwing.
   * `failed` words the failure around the error's own text.
   */
  async function act(failed: (detail: string) => string, action: () => Promise<void>) {
    setBusy(true);
    setMessage(null);
    try {
      await action();
    } catch (error) {
      setMessage(failed(error instanceof Error ? error.message : String(error)));
    } finally {
      setBusy(false);
    }
  }

  return {
    state,
    label,
    setLabel,
    devices,
    message,
    busy,
    async load() {
      if (!deps.browser.supported()) {
        setState('unsupported');
        return;
      }
      await act(loadingFailed, async () => {
        vapidKey = await deps.api.vapidKey();
        if (vapidKey === null) {
          setState('not-configured');
          return;
        }
        await refresh();
        const subscribed = (await deps.browser.subscription()) !== null;
        if (deps.browser.permission() === 'denied') setState('blocked');
        else setState(subscribed && thisDevice() ? 'on' : 'off');
        const mine = thisDevice();
        if (mine?.device_label) setLabel(mine.device_label);
      });
    },
    async turnOn() {
      if (vapidKey === null) return;
      const key = vapidKey;
      await act(turningOnFailed, async () => {
        // The user's tap: the only place permission is asked.
        const permission = await deps.browser.requestPermission();
        if (permission !== 'granted') {
          setState('blocked');
          return;
        }
        const subscription = await deps.browser.subscribe(key);
        await deps.api.register({
          endpoint: subscription.endpoint,
          keys: subscription.keys,
          device_id: deps.deviceId(),
          device_label: label().trim() || defaultDeviceLabel(deps.platform),
          platform: deps.platform,
        });
        await refresh();
        setState('on');
        setMessage(format(t`Notifications are on for this device.`));
      });
    },
    async turnOff() {
      await act(turningOffFailed, async () => {
        await deps.browser.unsubscribe();
        const mine = thisDevice();
        if (mine) await deps.api.remove(mine.id);
        await refresh();
        setState('off');
        setMessage(format(t`Notifications are off for this device.`));
      });
    },
    async sendTest(id) {
      await act(sendingTestFailed, async () => {
        const status = await deps.api.test(id);
        setMessage(
          status === 'gone'
            ? format(t`That device no longer accepts notifications; it was removed.`)
            : format(t`A test notification was sent.`),
        );
        await refresh();
      });
    },
    async removeDevice(id) {
      await act(removingDeviceFailed, async () => {
        const removingThis = thisDevice()?.id === id;
        await deps.api.remove(id);
        if (removingThis) {
          await deps.browser.unsubscribe();
          setState('off');
        }
        await refresh();
      });
    },
  };
}
