/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for this device's Web Push settings (specs/Phone-PWA.md § Push).
 *
 * Mock justification: the hub's push routes are a recording `fetch` double
 * and the browser's Notification and PushManager are a hand-written double,
 * because jsdom has neither and no push service exists in a unit test. The real
 * routes, worker and an RFC 8030 endpoint are phn_m2_settings_e2e.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  createPushApi,
  createThisDeviceVM,
  defaultDeviceLabel,
  devicePlatform,
  type PushBrowser,
} from '../push-devices';

/** A fetch double answering the push routes from `routes`, recording each call. */
function hub(routes: Record<string, (init: RequestInit, url: URL) => Response>) {
  const calls: { method: string; url: string; body?: unknown }[] = [];
  const fetchFn = vi.fn(async (input: string, init: RequestInit = {}) => {
    const url = new URL(input, 'https://hub.example');
    const method = init.method ?? 'GET';
    calls.push({
      method,
      url: url.pathname + url.search,
      ...(init.body ? { body: JSON.parse(String(init.body)) } : {}),
    });
    const handler = routes[`${method} ${url.pathname}`];
    return handler ? handler(init, url) : new Response('{}', { status: 404 });
  });
  return { fetchFn: fetchFn as unknown as typeof fetch, calls };
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

describe('createPushApi', () => {
  it('reads the VAPID key, and is null when the hub has none (503)', async () => {
    const yes = hub({ 'GET /api/v1/push/vapid-public-key': () => json({ key: 'BKEY' }) });
    await expect(createPushApi({ fetch: yes.fetchFn }).vapidKey()).resolves.toBe('BKEY');
    const no = hub({
      'GET /api/v1/push/vapid-public-key': () => json({ error: 'unavailable' }, 503),
    });
    await expect(createPushApi({ fetch: no.fetchFn }).vapidKey()).resolves.toBeNull();
  });

  it('names the operator on a single-user daemon, and only after it says no user is known', async () => {
    const h = hub({
      'GET /api/v1/push/subscriptions': (_init, url) =>
        url.searchParams.get('user_id') === 'operator'
          ? json([])
          : json({ error: 'bad_request', detail: 'no user: name one with user_id' }, 400),
    });
    const api = createPushApi({ fetch: h.fetchFn });
    await expect(api.list()).resolves.toEqual([]);
    await api.list();
    expect(h.calls.map(c => c.url)).toEqual([
      '/api/v1/push/subscriptions',
      '/api/v1/push/subscriptions?user_id=operator',
      // Remembered: the next call names the operator at once.
      '/api/v1/push/subscriptions?user_id=operator',
    ]);
  });

  it('sends user_id in the body of a registration once it is known', async () => {
    const h = hub({
      'GET /api/v1/push/subscriptions': (_i, url) =>
        url.searchParams.get('user_id')
          ? json([])
          : json({ error: 'bad_request', detail: 'no user: …' }, 400),
      'POST /api/v1/push/subscriptions': () => json({ id: 's1' }, 201),
    });
    const api = createPushApi({ fetch: h.fetchFn });
    await api.list();
    await api.register({
      endpoint: 'https://push.example/1',
      keys: { p256dh: 'P', auth: 'A' },
      device_id: 'd',
      device_label: 'Android phone',
      platform: 'web-android',
    });
    expect(h.calls.at(-1)?.body).toMatchObject({ user_id: 'operator', device_id: 'd' });
  });

  it('names the user in the query for every route but registration (as the hub reads it)', async () => {
    const h = hub({
      'GET /api/v1/push/subscriptions': (_i, url) =>
        url.searchParams.get('user_id')
          ? json([])
          : json({ error: 'bad_request', detail: 'no user: …' }, 400),
      'POST /api/v1/push/subscriptions/s1/test': (_i, url) =>
        url.searchParams.get('user_id') === 'operator'
          ? json({ status: 'accepted' }, 202)
          : json({ error: 'bad_request', detail: 'no user: …' }, 400),
      'DELETE /api/v1/push/subscriptions/s1': (_i, url) =>
        new Response(null, { status: url.searchParams.get('user_id') ? 204 : 400 }),
    });
    const api = createPushApi({ fetch: h.fetchFn });
    await api.list();
    await expect(api.test('s1')).resolves.toBe('accepted');
    await expect(api.remove('s1')).resolves.toBeUndefined();
    const test = h.calls.find(c => c.url.startsWith('/api/v1/push/subscriptions/s1/test'));
    expect(test?.url).toBe('/api/v1/push/subscriptions/s1/test?user_id=operator');
    expect(test?.body).toBeUndefined();
  });

  it('a hub error other than "no user" is an error, not a retry', async () => {
    const h = hub({ 'GET /api/v1/push/subscriptions': () => json({ error: 'internal' }, 500) });
    await expect(createPushApi({ fetch: h.fetchFn }).list()).rejects.toThrow('500');
    expect(h.calls).toHaveLength(1);
  });
});

describe('the device', () => {
  it('has a platform and a default label from the phone kind', () => {
    expect(devicePlatform('Mozilla/5.0 (Linux; Android 14; Pixel 7)', 5)).toBe('web-android');
    expect(devicePlatform('Mozilla/5.0 (iPhone; CPU iPhone OS 17_0)', 5)).toBe('web-ios');
    expect(devicePlatform('Mozilla/5.0 (X11; Linux x86_64)', 0)).toBe('web');
    expect(defaultDeviceLabel('web-android')).toBe('Android phone');
    expect(defaultDeviceLabel('web-ios')).toBe('iPhone');
    expect(defaultDeviceLabel('web')).toBe('This browser');
  });
});

/** A browser double: permission, and a push manager holding one subscription. */
function browser(
  opts: { permission?: NotificationPermission; answer?: NotificationPermission } = {},
) {
  let permission: NotificationPermission = opts.permission ?? 'default';
  let subscription: { endpoint: string; keys: { p256dh: string; auth: string } } | null = null;
  const value: PushBrowser = {
    supported: () => true,
    permission: () => permission,
    requestPermission: vi.fn(async () => {
      permission = opts.answer ?? 'granted';
      return permission;
    }),
    subscription: async () => subscription,
    subscribe: vi.fn(async (key: string) => {
      subscription = { endpoint: `https://push.example/${key}`, keys: { p256dh: 'P', auth: 'A' } };
      return subscription;
    }),
    unsubscribe: vi.fn(async () => {
      subscription = null;
    }),
  };
  return value;
}

function deviceVM(b: PushBrowser, routes: Parameters<typeof hub>[0] = {}) {
  const devices: { id: string; device_id: string; device_label: string; platform: string }[] = [];
  const h = hub({
    'GET /api/v1/push/vapid-public-key': () => json({ key: 'BKEY' }),
    'GET /api/v1/push/subscriptions': () => json(devices),
    'POST /api/v1/push/subscriptions': init => {
      const body = JSON.parse(String(init.body));
      devices.push({ id: 's1', ...body });
      return json({ id: 's1' }, 201);
    },
    'DELETE /api/v1/push/subscriptions/s1': () => {
      devices.splice(0, 1);
      return new Response(null, { status: 204 });
    },
    'POST /api/v1/push/subscriptions/s1/test': () => json({ status: 'accepted' }, 202),
    ...routes,
  });
  const vm = createThisDeviceVM({
    api: createPushApi({ fetch: h.fetchFn }),
    browser: b,
    deviceId: () => 'device-1',
    platform: 'web-android',
  });
  return { vm, h, devices };
}

describe('createThisDeviceVM', () => {
  it('never asks for permission until the user taps Turn on', async () => {
    const b = browser();
    const { vm } = deviceVM(b);
    await vm.load();
    expect(vm.state()).toBe('off');
    expect(b.requestPermission).not.toHaveBeenCalled();
    expect(vm.label()).toBe('Android phone');
  });

  it('Turn on asks, subscribes with the hub key and registers under the label', async () => {
    const b = browser();
    const { vm, h, devices } = deviceVM(b);
    await vm.load();
    vm.setLabel('Kitchen phone');
    await vm.turnOn();
    expect(b.requestPermission).toHaveBeenCalledOnce();
    expect(b.subscribe).toHaveBeenCalledWith('BKEY');
    expect(h.calls.find(c => c.method === 'POST')?.body).toMatchObject({
      endpoint: 'https://push.example/BKEY',
      keys: { p256dh: 'P', auth: 'A' },
      device_id: 'device-1',
      device_label: 'Kitchen phone',
      platform: 'web-android',
    });
    expect(vm.state()).toBe('on');
    expect(vm.devices().map(d => d.device_label)).toEqual(['Kitchen phone']);
    expect(devices).toHaveLength(1);
  });

  it('a refused permission is "blocked", with nothing subscribed', async () => {
    const b = browser({ answer: 'denied' });
    const { vm, h } = deviceVM(b);
    await vm.load();
    await vm.turnOn();
    expect(vm.state()).toBe('blocked');
    expect(b.subscribe).not.toHaveBeenCalled();
    expect(h.calls.some(c => c.method === 'POST')).toBe(false);
  });

  it('a hub without a VAPID key says notifications are not set up', async () => {
    const { vm } = deviceVM(browser(), {
      'GET /api/v1/push/vapid-public-key': () => json({ error: 'unavailable' }, 503),
    });
    await vm.load();
    expect(vm.state()).toBe('not-configured');
  });

  it('Turn off unsubscribes and removes this device from the hub', async () => {
    const b = browser();
    const { vm, devices } = deviceVM(b);
    await vm.load();
    await vm.turnOn();
    await vm.turnOff();
    expect(b.unsubscribe).toHaveBeenCalledOnce();
    expect(devices).toHaveLength(0);
    expect(vm.state()).toBe('off');
  });

  it('sends a test notification to a listed device and says what the hub answered', async () => {
    const { vm, h } = deviceVM(browser());
    await vm.load();
    await vm.turnOn();
    await vm.sendTest('s1');
    expect(h.calls).toContainEqual(
      expect.objectContaining({ method: 'POST', url: '/api/v1/push/subscriptions/s1/test' }),
    );
    expect(vm.message()).toContain('sent');
  });

  it('is unsupported where the browser has no Push API', async () => {
    const b = { ...browser(), supported: () => false };
    const { vm } = deviceVM(b);
    await vm.load();
    expect(vm.state()).toBe('unsupported');
  });
});
