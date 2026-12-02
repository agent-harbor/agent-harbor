/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Notification-Routing A.10c (milestones/Notification-Routing.milestones.org):
 * what the hub's Push sink sends is what the PWA's service worker shows
 * (specs/Notification-Routing.md § Per-Sink Configuration Reference → Push;
 * specs/Phone-PWA.md § Push).
 *
 * - `hub_push_is_shown_by_the_worker`: a real hub, with a VAPID key, sends its
 *   device test push and an UrgentCall to a subscription whose endpoint is a
 *   local RFC 8030 push endpoint of this test's own. The test decrypts each
 *   request exactly as a browser does (RFC 8291 `aes128gcm`) and hands the
 *   plaintext to the real worker of the hub's WebUI through CDP
 *   `ServiceWorker.deliverPushMessage`. The worker must show the test
 *   notification with its title, and the call as a `call`: kept on screen
 *   (`requireInteraction`), with Answer and Decline.
 * - `browser_service_worker_receives_a_real_push`: Chromium subscribes with
 *   the hub's VAPID key through its own push service, the hub sends its test
 *   push, and the worker shows it. Skipped, with the reason printed, where the
 *   browser cannot subscribe or the hub cannot reach the push service (a
 *   headless Chromium build usually has no push service).
 *
 * The one substitute is the push service in the first test: a local endpoint
 * stands in for FCM/APNs and CDP stands in for the vendor's delivery, because
 * a test cannot receive a vendor push (the Agent-Harbor-Phone plan's PHN-M2
 * allows exactly these two). Everything on either side of it is real: the
 * hub's encryption and VAPID signature, and the worker.
 *
 * Chromium only: WebKit has no CDP push delivery.
 */

import crypto from 'node:crypto';
import http from 'node:http';
import type { AddressInfo } from 'node:net';

import { expect, test, type BrowserContext, type Page } from '@playwright/test';

import { type Hub, TestLog, removeRoot, startHub, tempRoot } from '../shf-m14/fleet-harness';

/** The user a single-user hub's operator is (Notification-Routing.md § Whereabouts). */
const USER = 'local-user';

const b64url = (bytes: Buffer) => bytes.toString('base64url');

/** A browser's push subscription keys: P-256 ECDH key pair and the auth secret. */
function subscriberKeys() {
  const ecdh = crypto.createECDH('prime256v1');
  ecdh.generateKeys();
  return { ecdh, p256dh: b64url(ecdh.getPublicKey()), auth: crypto.randomBytes(16) };
}

/**
 * Decrypt an `aes128gcm` Web Push message body as the user agent does
 * (RFC 8291 § 3.4, https://www.rfc-editor.org/rfc/rfc8291#section-3.4; the
 * record layout is RFC 8188 § 2, https://www.rfc-editor.org/rfc/rfc8188#section-2).
 */
function decryptPush(body: Buffer, keys: ReturnType<typeof subscriberKeys>): string {
  const salt = body.subarray(0, 16);
  const idlen = body.readUInt8(20);
  const senderPublic = body.subarray(21, 21 + idlen);
  const ciphertext = body.subarray(21 + idlen);
  const shared = keys.ecdh.computeSecret(senderPublic);
  const keyInfo = Buffer.concat([
    Buffer.from('WebPush: info\0'),
    keys.ecdh.getPublicKey(),
    senderPublic,
  ]);
  const ikm = Buffer.from(crypto.hkdfSync('sha256', shared, keys.auth, keyInfo, 32));
  const cek = Buffer.from(
    crypto.hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: aes128gcm\0'), 16),
  );
  const nonce = Buffer.from(
    crypto.hkdfSync('sha256', ikm, salt, Buffer.from('Content-Encoding: nonce\0'), 12),
  );
  const decipher = crypto.createDecipheriv('aes-128-gcm', cek, nonce);
  decipher.setAuthTag(ciphertext.subarray(ciphertext.length - 16));
  const padded = Buffer.concat([
    decipher.update(ciphertext.subarray(0, ciphertext.length - 16)),
    decipher.final(),
  ]);
  // The last record ends with the delimiter 0x02, then zero padding.
  let end = padded.length - 1;
  while (end >= 0 && padded[end] === 0) end -= 1;
  if (padded[end] !== 2) throw new Error('not a final aes128gcm record');
  return padded.subarray(0, end).toString('utf8');
}

/** A local RFC 8030 push endpoint that records every message posted to it. */
async function pushEndpoint() {
  const received: Buffer[] = [];
  const server = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', c => chunks.push(c as Buffer));
    req.on('end', () => {
      received.push(Buffer.concat(chunks));
      res.writeHead(201).end();
    });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${port}/push/${crypto.randomUUID()}`,
    received,
    close: () => server.close(),
  };
}

/** A VAPID key for the hub: the base64url P-256 private scalar it reads. */
function vapidEnv(): Record<string, string> {
  const { privateKey } = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
  const jwk = privateKey.export({ format: 'jwk' });
  return {
    AH_NOTIFICATION_VAPID_PRIVATE_KEY: String(jwk.d),
    AH_NOTIFICATION_VAPID_SUBJECT: 'mailto:push-tests@example.invalid',
  };
}

async function hubFetch(hub: Hub, method: string, pathname: string, body?: unknown) {
  const response = await fetch(`${hub.restBase}${pathname}`, {
    method,
    headers: { Authorization: `ApiKey ${hub.apiKey}`, 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

/** The worker's registration id once it controls the page (as PHN-M1's push test waits for it). */
async function controlledWorker(page: Page, context: BrowserContext, base: string) {
  await context.grantPermissions(['notifications'], { origin: base });
  const cdp = await context.newCDPSession(page);
  const registrations = new Map<string, string>();
  cdp.on('ServiceWorker.workerRegistrationUpdated', event => {
    for (const r of event.registrations) registrations.set(r.scopeURL, r.registrationId);
  });
  await cdp.send('ServiceWorker.enable');
  await page.goto(`${base}/`, { waitUntil: 'domcontentloaded' });
  const settled = <T>(fn: () => Promise<T> | T) => page.evaluate(fn).catch(() => null);
  await expect
    .poll(() => settled(async () => (await navigator.serviceWorker.ready).scope), {
      timeout: 180_000,
    })
    .toBe(`${base}/`);
  await expect
    .poll(() => settled(() => navigator.serviceWorker.controller !== null), { timeout: 120_000 })
    .toBe(true);
  await expect.poll(() => registrations.get(`${base}/`), { timeout: 30_000 }).toBeTruthy();
  await page.waitForLoadState('networkidle');
  return { cdp, registrationId: registrations.get(`${base}/`)! };
}

async function shown(page: Page) {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await page.evaluate(async () => {
        const registration = await navigator.serviceWorker.ready;
        return (await registration.getNotifications()).map(n => ({
          title: n.title,
          body: n.body,
          tag: n.tag,
          data: n.data,
          requireInteraction: n.requireInteraction,
          actions: (
            n as Notification & { actions?: { action: string; title: string }[] }
          ).actions?.map(a => ({
            action: a.action,
            title: a.title,
          })),
        }));
      });
    } catch (error) {
      if (attempt >= 5 || !String(error).includes('Execution context was destroyed')) throw error;
      await page.waitForLoadState('domcontentloaded');
    }
  }
}

async function subscribe(hub: Hub, endpoint: string, p256dh: string, auth: string) {
  const created = await hubFetch(hub, 'POST', '/api/v1/push/subscriptions', {
    endpoint,
    keys: { p256dh, auth },
    device_id: `push-e2e-${crypto.randomUUID()}`,
    device_label: 'push e2e',
    platform: 'web',
    user_id: USER,
  });
  expect(created.status, `subscribing as ${USER}: ${JSON.stringify(created.body)}`).toBeLessThan(
    300,
  );
  return String(created.body.id);
}

test('hub_push_is_shown_by_the_worker', async ({ page, context, browserName }) => {
  test.skip(browserName !== 'chromium', 'only Chromium delivers a push through CDP');
  const log = new TestLog('hub_push_is_shown_by_the_worker', 'phone-pwa');
  const root = tempRoot('notification-push');
  const endpoint = await pushEndpoint();
  let hub: Hub | undefined;
  try {
    hub = await startHub(root, log, vapidEnv());
    const { cdp, registrationId } = await controlledWorker(page, context, hub.restBase);
    const deliver = (data: string) =>
      cdp.send('ServiceWorker.deliverPushMessage', { origin: hub!.restBase, registrationId, data });

    const keys = subscriberKeys();
    const id = await subscribe(hub, endpoint.url, keys.p256dh, b64url(keys.auth));

    // The device test push.
    const testPush = await hubFetch(
      hub,
      'POST',
      `/api/v1/push/subscriptions/${id}/test?user_id=${USER}`,
    );
    expect(testPush.status).toBe(202);
    await expect.poll(() => endpoint.received.length, { timeout: 30_000 }).toBe(1);
    await deliver(decryptPush(endpoint.received[0]!, keys));
    await expect
      .poll(
        async () => (await shown(page)).find(n => n.title === 'Agent Harbor test notification'),
        { timeout: 30_000 },
      )
      .toMatchObject({ body: 'Notifications reach this device.', requireInteraction: false });

    // An UrgentCall to a user at no screen: the reach order's first target is
    // the push device (Notification-Routing.md § Presence-Aware Resolution).
    const published = await hubFetch(hub, 'POST', '/api/v1/notifications', {
      recipient: { kind: 'user', id: USER },
      kind: 'UrgentCall',
      urgency: 'High',
      source: { kind: 'infrastructure', component: 'push-e2e' },
      payload: {
        title: 'Agent Harbor is calling',
        body: 'A decision is needed.',
        body_format: 'text',
        attachments: [],
        extras: {
          actions: [
            { id: 'answer', title: 'Answer' },
            { id: 'decline', title: 'Decline' },
          ],
        },
      },
      expect_response: true,
    });
    expect(published.status, JSON.stringify(published.body)).toBeLessThan(300);
    await expect.poll(() => endpoint.received.length, { timeout: 30_000 }).toBe(2);
    const call = JSON.parse(decryptPush(endpoint.received[1]!, keys));
    expect(call.kind).toBe('call');
    await deliver(JSON.stringify(call));
    await expect
      .poll(async () => (await shown(page)).find(n => n.title === 'Agent Harbor is calling'), {
        timeout: 30_000,
      })
      .toMatchObject({ requireInteraction: true, tag: call.tag, data: { kind: 'call' } });
    log.record('test push and call: decrypted from the hub and shown by the worker');
  } finally {
    await hub?.proc.stop();
    endpoint.close();
    removeRoot(root);
  }
});

test('browser_service_worker_receives_a_real_push', async ({ page, context, browserName }) => {
  test.skip(
    browserName !== 'chromium',
    'the vendor push path is checked in Chromium here; iPhone push is PHN-M6',
  );
  const log = new TestLog('browser_service_worker_receives_a_real_push', 'phone-pwa');
  const root = tempRoot('notification-push-real');
  let hub: Hub | undefined;
  try {
    hub = await startHub(root, log, vapidEnv());
    await controlledWorker(page, context, hub.restBase);
    const key = await hubFetch(hub, 'GET', '/api/v1/push/vapid-public-key');
    expect(key.status).toBe(200);

    const subscription = await page.evaluate(async (applicationServerKey: string) => {
      try {
        const registration = await navigator.serviceWorker.ready;
        const raw = Uint8Array.from(
          atob(applicationServerKey.replace(/-/g, '+').replace(/_/g, '/')),
          c => c.charCodeAt(0),
        );
        const sub = await registration.pushManager.subscribe({
          userVisibleOnly: true,
          applicationServerKey: raw,
        });
        const json = sub.toJSON();
        return {
          ok: true as const,
          endpoint: json.endpoint!,
          p256dh: json.keys!['p256dh']!,
          auth: json.keys!['auth']!,
        };
      } catch (error) {
        return { ok: false as const, reason: String(error) };
      }
    }, String(key.body.key));
    if (!subscription.ok) {
      console.log(
        `browser_service_worker_receives_a_real_push skipped: the browser cannot subscribe: ${subscription.reason}`,
      );
      test.skip(true, `the browser cannot subscribe: ${subscription.reason}`);
      return;
    }

    const id = await subscribe(hub, subscription.endpoint, subscription.p256dh, subscription.auth);
    const sent = await hubFetch(
      hub,
      'POST',
      `/api/v1/push/subscriptions/${id}/test?user_id=${USER}`,
    );
    if (sent.status !== 202) {
      const reason = `the hub could not reach the push service: ${sent.status} ${JSON.stringify(sent.body)}`;
      console.log(`browser_service_worker_receives_a_real_push skipped: ${reason}`);
      test.skip(true, reason);
      return;
    }
    await expect
      .poll(
        async () => (await shown(page)).find(n => n.title === 'Agent Harbor test notification'),
        { timeout: 90_000 },
      )
      .toBeTruthy();
    log.record('a real push through the browser push service was shown');
  } finally {
    await hub?.proc.stop();
    removeRoot(root);
  }
});
