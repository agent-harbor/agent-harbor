/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PHN-M2 (milestones/2026-11-27-Agent-Harbor-Phone.milestones.org): this
 * device's notifications in Settings (specs/Phone-PWA.md § Push), over
 * Notification-Routing's push-subscription routes.
 *
 * `phn_m2_settings_e2e`: on an emulated Pixel 7, Settings → Notifications →
 * Turn on registers this device under its label with the hub; the device is
 * listed; "Send a test notification" makes the hub deliver an encrypted,
 * VAPID-signed push to the device's push endpoint; Turn off removes it from
 * the hub.
 *
 * Real: the workstation daemon (`ah server start`) with a VAPID key this test
 * generates, its push routes and Web Push provider, the CSR WebUI, the
 * Notification permission (granted to the context), and the page's buttons.
 *
 * One stand-in, which PHN-M2's plan allows: the push service. Headless
 * Chromium has no vendor push service to subscribe with, so a script added
 * before the page loads makes `PushManager.subscribe` return a subscription
 * whose endpoint is a local RFC 8030 endpoint this test runs, with real P-256
 * and auth keys; the hub then delivers to it as it would to FCM. Delivery
 * through a vendor's service is PHN-M6's (real devices).
 *
 * Chromium only (WebKit has no Push API outside an installed iOS app).
 */

import * as crypto from 'node:crypto';
import * as http from 'node:http';
import type { AddressInfo } from 'node:net';
import * as path from 'node:path';

import { chromium, devices, expect, test } from '@playwright/test';

import { TestLog, removeRoot, startWorkstation, tempRoot } from '../shf-m14/fleet-harness';

const b64url = (bytes: Buffer) =>
  bytes.toString('base64').replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');

/** What the local push endpoint received. */
interface ReceivedPush {
  path: string;
  headers: http.IncomingHttpHeaders;
  bytes: number;
}

/** A local RFC 8030 push endpoint: it accepts every push (201) and keeps it. */
async function pushEndpoint() {
  const received: ReceivedPush[] = [];
  const server = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', chunk => chunks.push(chunk));
    req.on('end', () => {
      received.push({
        path: req.url ?? '',
        headers: req.headers,
        bytes: Buffer.concat(chunks).length,
      });
      res.writeHead(201).end();
    });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const port = (server.address() as AddressInfo).port;
  return { url: `http://127.0.0.1:${port}/push/device-1`, received, close: () => server.close() };
}

test('phn_m2_settings_e2e', async ({ browserName }, testInfo) => {
  test.skip(browserName !== 'chromium', 'WebKit has no Push API outside an installed iOS app');
  testInfo.setTimeout(600_000);
  const log = new TestLog('phn_m2_settings_e2e', 'phone-pwa');
  const root = tempRoot('phone-pwa-push-settings');
  const endpoint = await pushEndpoint();
  // The hub's VAPID key: a P-256 private scalar, base64url (RFC 8292).
  const vapid = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
  const vapidPrivate = vapid.privateKey.export({ format: 'jwk' }).d!;
  // The device's subscription keys, as a browser makes them (RFC 8291).
  const device = crypto.createECDH('prime256v1');
  device.generateKeys();
  const subscription = {
    endpoint: endpoint.url,
    p256dh: b64url(device.getPublicKey()),
    auth: b64url(crypto.randomBytes(16)),
  };
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  try {
    workstation = await startWorkstation(root, undefined, log, {
      AH_NOTIFICATION_VAPID_PRIVATE_KEY: vapidPrivate,
      AH_NOTIFICATION_VAPID_SUBJECT: 'mailto:push-test@example.invalid',
      XDG_DATA_HOME: path.join(root, 'xdg-data'),
    });
    const base = workstation.restUrl;
    const browser = await chromium.launch({
      args: ['--no-sandbox', '--disable-dev-shm-usage', '--no-zygote'],
      ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
        ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE }
        : {}),
    });
    try {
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

      // Off at first, with the phone's kind as the name; nothing asked yet.
      await expect(page.getByTestId('push-turn-on')).toBeVisible({ timeout: 60_000 });
      await expect(page.getByTestId('push-device-label')).toHaveValue('Android phone');

      // Turn on: registered with the hub under the edited name.
      await page.getByTestId('push-device-label').fill('Test phone');
      await page.getByTestId('push-turn-on').click();
      await expect(page.getByTestId('push-turn-off')).toBeVisible();
      await expect(page.getByTestId('push-device')).toHaveCount(1);
      await expect(page.getByTestId('push-device')).toContainText('Test phone');

      // A test notification reaches the device's push endpoint, encrypted and signed.
      await page.getByTestId('push-device-test').click();
      await expect(page.getByTestId('push-message')).toContainText('test notification was sent');
      await expect.poll(() => endpoint.received.length, { timeout: 30_000 }).toBe(1);
      const [push] = endpoint.received;
      log.record(`push received: ${JSON.stringify({ ...push, headers: push!.headers })}`);
      expect(push!.path).toBe('/push/device-1');
      expect(push!.headers['content-encoding']).toBe('aes128gcm');
      expect(String(push!.headers['authorization'])).toMatch(/^vapid t=.+, k=.+/);
      expect(push!.bytes).toBeGreaterThan(86); // RFC 8188 header + an encrypted record

      // Turn off: the hub has no subscription for this user any more.
      await page.getByTestId('push-turn-off').click();
      await expect(page.getByTestId('push-turn-on')).toBeVisible();
      await expect(page.getByTestId('push-device')).toHaveCount(0);
      await context.close();
    } finally {
      await browser.close();
    }
  } finally {
    endpoint.close();
    await workstation?.proc.stop();
    removeRoot(root);
  }
});
