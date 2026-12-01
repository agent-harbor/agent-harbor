/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PHN-M2 (milestones/2026-11-27-Agent-Harbor-Phone.milestones.org): Web Push
 * on the phone (specs/Phone-PWA.md § Push), over Notification-Routing's
 * push-subscription routes and Web Push provider.
 *
 * - `phn_m2_settings_e2e`: on an emulated Pixel 7, Settings → Notifications →
 *   Turn on registers this device under its label with the hub; the device is
 *   listed; "Send a test notification" makes the hub deliver an encrypted,
 *   VAPID-signed push to the device's push endpoint; Turn off removes it.
 * - `phn_m2_push_e2e` (the hub's half; the worker's notification, click and
 *   retract are phn_m1_worker_push_e2e): the hub's test push is decrypted at
 *   the push endpoint with the device's keys (RFC 8291, aes128gcm), carries the
 *   payload of Phone-PWA.md § Push, and, delivered to the real worker, shows a
 *   notification with its tag.
 * - `phn_m2_subscription_expiry`: when the push service answers 410 Gone, the
 *   hub drops the subscription; the page says the device no longer accepts
 *   notifications and lists it no more.
 *
 * Real: the workstation daemon (`ah server start`) with a VAPID key this test
 * generates, its push routes and Web Push provider, the CSR WebUI and its
 * worker, the Notification permission (granted to the context), and the page's
 * buttons.
 *
 * One stand-in, which PHN-M2's plan allows: the push service. Headless
 * Chromium has no vendor push service to subscribe with, so a script added
 * before the page loads makes `PushManager.subscribe` return a subscription
 * whose endpoint is a local RFC 8030 endpoint this test runs, with real P-256
 * and auth keys; the hub then delivers to it as it would to FCM, and the test
 * decrypts what it gets. Delivery through a vendor's service is PHN-M6's.
 *
 * Chromium only (WebKit has no Push API outside an installed iOS app).
 */

import * as crypto from 'node:crypto';
import * as http from 'node:http';
import type { AddressInfo } from 'node:net';
import * as path from 'node:path';

import { chromium, devices, expect, test, type Page } from '@playwright/test';

import { TestLog, removeRoot, startWorkstation, tempRoot } from '../shf-m14/fleet-harness';

const b64url = (bytes: Buffer) =>
  bytes.toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

/** What the local push endpoint received. */
interface ReceivedPush {
  path: string;
  headers: http.IncomingHttpHeaders;
  body: Buffer;
}

/** A local RFC 8030 push endpoint: it answers every push with `status` and keeps it. */
async function pushEndpoint(status: number) {
  const received: ReceivedPush[] = [];
  const server = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      received.push({ path: req.url ?? '', headers: req.headers, body: Buffer.concat(chunks) });
      res.writeHead(status).end();
    });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const port = (server.address() as AddressInfo).port;
  return { url: `http://127.0.0.1:${port}/push/device-1`, received, close: () => server.close() };
}

/**
 * Decrypt a Web Push message body as the browser would (RFC 8291 § 3.4, with
 * RFC 8188's aes128gcm header): salt(16) | rs(4) | idlen(1) | keyid (the
 * application server's public key) | one encrypted record.
 */
function decryptPush(body: Buffer, device: crypto.ECDH, authSecret: Buffer): string {
  const salt = body.subarray(0, 16);
  const idlen = body.readUInt8(20);
  const serverPublic = body.subarray(21, 21 + idlen);
  const record = body.subarray(21 + idlen);
  const ecdhSecret = device.computeSecret(serverPublic);
  const keyInfo = Buffer.concat([
    Buffer.from('WebPush: info\0'),
    device.getPublicKey(),
    serverPublic,
  ]);
  const ikm = Buffer.from(crypto.hkdfSync('sha256', ecdhSecret, authSecret, keyInfo, 32));
  const cek = Buffer.from(
    crypto.hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: aes128gcm\0'), 16),
  );
  const nonce = Buffer.from(
    crypto.hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: nonce\0'), 12),
  );
  const decipher = crypto.createDecipheriv('aes-128-gcm', cek, nonce);
  decipher.setAuthTag(record.subarray(record.length - 16));
  const padded = Buffer.concat([
    decipher.update(record.subarray(0, record.length - 16)),
    decipher.final(),
  ]);
  // The last record ends with the delimiter 0x02, then zero padding (RFC 8188 § 2).
  let end = padded.length - 1;
  while (end >= 0 && padded[end] === 0) end -= 1;
  if (padded[end] !== 2) throw new Error('no last-record delimiter');
  return padded.subarray(0, end).toString('utf8');
}

interface PushSettings {
  page: Page;
  base: string;
  log: TestLog;
  endpoint: Awaited<ReturnType<typeof pushEndpoint>>;
  device: crypto.ECDH;
  authSecret: Buffer;
}

/**
 * A hub with a generated VAPID key, a Pixel 7 page signed in on Settings →
 * Notifications, and the stand-in push service answering `status`.
 */
async function withPushSettings(
  name: string,
  status: number,
  body: (s: PushSettings) => Promise<void>,
) {
  const log = new TestLog(name, 'phone-pwa');
  const root = tempRoot('phone-pwa-push-settings');
  const endpoint = await pushEndpoint(status);
  // The hub's VAPID key: a P-256 private scalar, base64url (RFC 8292).
  const vapid = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
  const vapidPrivate = vapid.privateKey.export({ format: 'jwk' }).d!;
  // The device's subscription keys, as a browser makes them (RFC 8291).
  const device = crypto.createECDH('prime256v1');
  device.generateKeys();
  const authSecret = crypto.randomBytes(16);
  const subscription = {
    endpoint: endpoint.url,
    p256dh: b64url(device.getPublicKey()),
    auth: b64url(authSecret),
  };
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  const browser = await chromium.launch({
    args: ['--no-sandbox', '--disable-dev-shm-usage', '--no-zygote'],
    ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
      ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE }
      : {}),
  });
  try {
    workstation = await startWorkstation(root, undefined, log, {
      AH_NOTIFICATION_VAPID_PRIVATE_KEY: vapidPrivate,
      AH_NOTIFICATION_VAPID_SUBJECT: 'mailto:push-test@example.invalid',
      XDG_DATA_HOME: path.join(root, 'xdg-data'),
    });
    const base = workstation.restUrl;
    const context = await browser.newContext({ ...devices['Pixel 7'] });
    await context.grantPermissions(['notifications'], { origin: base });
    // The stand-in push service (see the header).
    await context.addInitScript(sub => {
      let current: unknown = null;
      const make = () => ({
        endpoint: sub.endpoint,
        toJSON: () => ({ endpoint: sub.endpoint, keys: { p256dh: sub.p256dh, auth: sub.auth } }),
        unsubscribe: async () => {
          current = null;
          return true;
        },
      });
      PushManager.prototype.subscribe = async function () {
        current = make();
        return current as PushSubscription;
      };
      PushManager.prototype.getSubscription = async function () {
        return current as PushSubscription | null;
      };
    }, subscription);
    const page = await context.newPage();
    page.on('pageerror', error => log.record(`pageerror: ${String(error)}`));
    await page.goto(await workstation.loginUrl());
    await page.goto(`${base}/settings`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    await page.getByRole('tab', { name: 'Notifications' }).click();
    await expect(page.getByTestId('push-turn-on')).toBeVisible({ timeout: 60_000 });
    await body({ page, base, log, endpoint, device, authSecret });
    await context.close();
  } finally {
    await browser.close();
    endpoint.close();
    await workstation?.proc.stop();
    removeRoot(root);
  }
}

/** Turn notifications on under `label` and wait until the device is listed. */
async function turnOn(page: Page, label: string) {
  await page.getByTestId('push-device-label').fill(label);
  await page.getByTestId('push-turn-on').click();
  await expect(page.getByTestId('push-turn-off')).toBeVisible();
  await expect(page.getByTestId('push-device')).toHaveCount(1);
}

test('phn_m2_settings_e2e', async ({ browserName }, testInfo) => {
  test.skip(browserName !== 'chromium', 'WebKit has no Push API outside an installed iOS app');
  testInfo.setTimeout(600_000);
  await withPushSettings('phn_m2_settings_e2e', 201, async ({ page, log, endpoint }) => {
    // Off at first, with the phone's kind as the name; nothing asked yet.
    await expect(page.getByTestId('push-device-label')).toHaveValue('Android phone');

    // Turn on: registered with the hub under the edited name.
    await turnOn(page, 'Test phone');
    await expect(page.getByTestId('push-device')).toContainText('Test phone');

    // A test notification reaches the device's push endpoint, encrypted and signed.
    await page.getByTestId('push-device-test').click();
    await expect(page.getByTestId('push-message')).toContainText('test notification was sent');
    await expect.poll(() => endpoint.received.length, { timeout: 30_000 }).toBe(1);
    const [push] = endpoint.received;
    log.record(
      `push received: ${push!.path} ${JSON.stringify(push!.headers)} ${push!.body.length} B`,
    );
    expect(push!.path).toBe('/push/device-1');
    expect(push!.headers['content-encoding']).toBe('aes128gcm');
    expect(String(push!.headers['authorization'])).toMatch(/^vapid t=.+, k=.+/);
    expect(push!.body.length).toBeGreaterThan(86); // RFC 8188 header + an encrypted record

    // Turn off: the hub has no subscription for this user any more.
    await page.getByTestId('push-turn-off').click();
    await expect(page.getByTestId('push-turn-on')).toBeVisible();
    await expect(page.getByTestId('push-device')).toHaveCount(0);
  });
});

test('phn_m2_push_e2e', async ({ browserName }, testInfo) => {
  test.skip(browserName !== 'chromium', 'only Chromium delivers a push through CDP');
  testInfo.setTimeout(600_000);
  await withPushSettings(
    'phn_m2_push_e2e',
    201,
    async ({ page, base, log, endpoint, device, authSecret }) => {
      await turnOn(page, 'Test phone');
      await page.getByTestId('push-device-test').click();
      await expect.poll(() => endpoint.received.length, { timeout: 30_000 }).toBe(1);

      // The device's keys decrypt the hub's push; it is the payload the worker reads.
      const text = decryptPush(endpoint.received[0]!.body, device, authSecret);
      log.record(`decrypted push: ${text}`);
      const payload = JSON.parse(text) as { kind: string; tag: string; title: string };
      expect(['notification', 'call', 'retract']).toContain(payload.kind);
      expect(typeof payload.tag).toBe('string');
      expect(payload.title.length).toBeGreaterThan(0);

      // Delivered to the real worker, it shows a notification with its tag.
      const cdp = await page.context().newCDPSession(page);
      const registrations = new Map<string, string>();
      cdp.on('ServiceWorker.workerRegistrationUpdated', event => {
        for (const r of event.registrations) registrations.set(r.scopeURL, r.registrationId);
      });
      await cdp.send('ServiceWorker.enable');
      await expect.poll(() => registrations.get(`${base}/`), { timeout: 60_000 }).toBeTruthy();
      await cdp.send('ServiceWorker.deliverPushMessage', {
        origin: base,
        registrationId: registrations.get(`${base}/`)!,
        data: text,
      });
      await expect
        .poll(
          () =>
            page
              .evaluate(async () =>
                (await (await navigator.serviceWorker.ready).getNotifications()).map(n => n.tag),
              )
              .catch(() => [] as string[]),
          { timeout: 30_000 },
        )
        .toContain(payload.tag);
    },
  );
});

test('phn_m2_subscription_expiry', async ({ browserName }, testInfo) => {
  test.skip(browserName !== 'chromium', 'WebKit has no Push API outside an installed iOS app');
  testInfo.setTimeout(600_000);
  // The push service says the subscription is gone (RFC 8030 § 7.3).
  await withPushSettings('phn_m2_subscription_expiry', 410, async ({ page, endpoint }) => {
    await turnOn(page, 'Old phone');
    await page.getByTestId('push-device-test').click();
    await expect.poll(() => endpoint.received.length, { timeout: 30_000 }).toBe(1);
    await expect(page.getByTestId('push-message')).toContainText('no longer accepts');
    await expect(page.getByTestId('push-device')).toHaveCount(0);
  });
});
