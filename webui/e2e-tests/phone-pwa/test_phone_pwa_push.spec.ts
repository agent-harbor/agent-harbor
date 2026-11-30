/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PHN-M1 (milestones/2026-11-27-Agent-Harbor-Phone.milestones.org): the
 * service worker's push and notificationclick handlers (specs/Phone-PWA.md
 * § The Service Worker, § Push).
 *
 * `phn_m1_worker_push_e2e`: pushes are delivered to the real worker of a real
 * hub's WebUI through CDP `ServiceWorker.deliverPushMessage`, as § Testing
 * says. A `notification` push shows its title, body and tag; a `call` push
 * stays until acted on; a `retract` closes the notification with its tag; a
 * push that is not the spec's shape still shows a plain notification (a push
 * must always show one); a URL from another origin is never opened. A click
 * on a shown notification takes the open window of the app to the push's URL.
 *
 * Nothing is stubbed. The click is the one step not driven from outside: a
 * headless browser has no notification to click, and a script-made
 * `notificationclick` cannot extend its lifetime, so the test calls, inside
 * the worker, the function the worker's click listener runs
 * (`openFromNotification`), with the real notification the push showed.
 *
 * Chromium only: WebKit has no CDP push delivery; push on a real iPhone is
 * PHN-M6's.
 */

import { expect, test, type Page } from '@playwright/test';

import { TestLog, removeRoot, startHub, tempRoot } from '../shf-m14/fleet-harness';

/**
 * The notifications the worker is showing now. Read from the page, which the
 * signed-out app may be navigating (a click's URL redirects to sign-in): a read
 * that a navigation interrupts is repeated on the new page.
 */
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
        }));
      });
    } catch (error) {
      if (attempt >= 5 || !String(error).includes('Execution context was destroyed')) throw error;
      await page.waitForLoadState('domcontentloaded');
    }
  }
}

test('phn_m1_worker_push_e2e', async ({ page, context, browserName }) => {
  test.skip(browserName !== 'chromium', 'only Chromium delivers a push through CDP');
  const log = new TestLog('phn_m1_worker_push_e2e', 'phone-pwa');
  const root = tempRoot('phone-pwa-push');
  let hub: Awaited<ReturnType<typeof startHub>> | undefined;
  try {
    hub = await startHub(root, log);
    const base = hub.restBase;
    await context.grantPermissions(['notifications'], { origin: base });

    const cdp = await context.newCDPSession(page);
    const registrations = new Map<string, string>();
    // What the worker does, in the test's log: its console, its version and
    // status changes (a worker that restarts or is replaced mid-test would
    // show here), so a failure can be read without a rerun.
    const watchWorker = (w: {
      url(): string;
      on(e: 'console', f: (m: { text(): string }) => void): void;
    }) => w.on('console', m => log.record(`worker console (${w.url()}): ${m.text()}`));
    context.serviceWorkers().forEach(watchWorker);
    context.on('serviceworker', watchWorker);
    cdp.on('ServiceWorker.workerVersionUpdated', event => {
      for (const v of event.versions) {
        log.record(`worker version ${v.versionId}: ${v.runningStatus} ${v.status}`);
      }
    });
    cdp.on('ServiceWorker.workerRegistrationUpdated', event => {
      for (const r of event.registrations) registrations.set(r.scopeURL, r.registrationId);
    });
    await cdp.send('ServiceWorker.enable');

    await page.goto(`${base}/`, { waitUntil: 'domcontentloaded' });
    // The signed-out app navigates to its sign-in page right after load; an
    // evaluate caught by that is retried. Installing caches the whole shell
    // (hundreds of files), which on a loaded host takes over a minute.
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
    const registrationId = registrations.get(`${base}/`)!;
    await page.waitForLoadState('networkidle');

    // Observers inside the worker, beside its own listeners: every push event
    // it receives and every unhandled rejection, so the log tells a push that
    // never arrived from one whose notification failed.
    const appWorker = () => context.serviceWorkers().find(w => w.url() === `${base}/sw.js`);
    await appWorker()!.evaluate(() => {
      const sw = self as unknown as { __seen: string[] } & ServiceWorkerGlobalScope;
      sw.__seen = [];
      sw.addEventListener('push', event => {
        sw.__seen.push(`push ${event.data?.text() ?? '(no data)'}`);
      });
      // Record each showNotification call the worker makes and how it ends.
      const show = sw.registration.showNotification.bind(sw.registration);
      sw.registration.showNotification = (title: string, options?: NotificationOptions) => {
        const t0 = Date.now();
        sw.__seen.push(`show ${title}`);
        return show(title, options).then(
          () => void sw.__seen.push(`shown ${title} after ${Date.now() - t0} ms`),
          error => {
            sw.__seen.push(`show failed ${title}: ${String(error)}`);
            throw error;
          },
        );
      };
      sw.addEventListener('unhandledrejection', event => {
        sw.__seen.push(`unhandledrejection ${String(event.reason)}`);
      });
    });
    const workerSeen = async () =>
      (await appWorker()?.evaluate(() => (self as unknown as { __seen?: string[] }).__seen)) ??
      '(no worker)';

    const push = async (data: unknown) => {
      const payload = typeof data === 'string' ? data : JSON.stringify(data);
      await cdp.send('ServiceWorker.deliverPushMessage', {
        origin: base,
        registrationId,
        data: payload,
      });
      log.record(
        `push delivered: ${payload}; showing: ${JSON.stringify((await shown(page)).map(n => n.tag))}; worker saw: ${JSON.stringify(await workerSeen())}`,
      );
    };

    // A notification: title, body and tag as sent, the URL kept for the click.
    await push({
      v: 1,
      kind: 'notification',
      id: 'n-1',
      tag: 'task-42',
      title: 'Task 42 needs you',
      body: 'An approval is waiting',
      url: '/inbox',
    });
    await expect
      .poll(() => shown(page))
      .toEqual([
        {
          title: 'Task 42 needs you',
          body: 'An approval is waiting',
          tag: 'task-42',
          data: { id: 'n-1', kind: 'notification', url: '/inbox' },
          requireInteraction: false,
        },
      ]);

    // A call stays until acted on.
    await push({
      v: 1,
      kind: 'call',
      id: 'c-1',
      tag: 'call-7',
      title: 'Vega is calling',
      body: 'About task 42',
      url: '/calls/7',
    });
    await expect
      .poll(async () => (await shown(page)).find(n => n.tag === 'call-7')?.requireInteraction)
      .toBe(true);

    // A retract closes the notification with its tag, and only that one.
    await push({ v: 1, kind: 'retract', id: 'c-1', tag: 'call-7', title: '', body: '', url: '' });
    await expect.poll(async () => (await shown(page)).map(n => n.tag)).toEqual(['task-42']);

    // Not the spec's shape: a plain notification, never nothing.
    await push('not json');
    await expect
      .poll(async () => (await shown(page)).filter(n => n.title === 'Agent Harbor').length)
      .toBe(1);

    // A URL on another origin is never kept for the click.
    await push({
      v: 1,
      kind: 'notification',
      id: 'n-2',
      tag: 'elsewhere',
      title: 'Elsewhere',
      body: '',
      url: 'https://attacker.example/phish',
    });
    await expect
      .poll(async () => (await shown(page)).find(n => n.tag === 'elsewhere')?.data?.url)
      .toBe('/');

    // A click takes the app's open window to the push's URL, and closes it.
    const worker = context.serviceWorkers().find(w => w.url() === `${base}/sw.js`);
    expect(worker, 'the app worker').toBeTruthy();
    await worker!.evaluate(async () => {
      const sw = self as unknown as ServiceWorkerGlobalScope & {
        openFromNotification(notification: Notification, action: string): Promise<void>;
      };
      const [notification] = await sw.registration.getNotifications({ tag: 'task-42' });
      // What the worker's notificationclick listener runs for a click.
      await sw.openFromNotification(notification!, '');
    });
    await expect(page).toHaveURL(`${base}/inbox`, { timeout: 30_000 });
    await expect.poll(async () => (await shown(page)).some(n => n.tag === 'task-42')).toBe(false);
    log.record('push, retract, fallback, origin check and click: ok');
  } finally {
    await hub?.proc.stop();
    removeRoot(root);
  }
});
