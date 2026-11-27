/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PHN-M1 (milestones/2026-11-27-Agent-Harbor-Phone.milestones.org): the hub's
 * WebUI is an installable app (specs/Phone-PWA.md § The Manifest, § The
 * Service Worker, § Security).
 *
 * Everything is real: an `ah server start` hub of this test's own serving the
 * CSR build with its own headers, and an emulated phone (Pixel 7 in Chromium,
 * iPhone 13 in WebKit). Nothing is mocked.
 *
 * - `phn_m1_installability_e2e`: the manifest parses with every member the
 *   spec names, each icon is a PNG of its declared size, the document links
 *   the manifest and the Apple touch icon, the service worker registers with
 *   the whole app as its scope and takes control, the shell opens offline
 *   from its cache, and no `/api/` response is ever cached or answered
 *   offline.
 * - `phn_m1_permissions_policy`: the hub's own pages may use the microphone,
 *   and a frame from another origin may not.
 */

import { expect, test, type Page } from '@playwright/test';

import { type Hub, TestLog, removeRoot, startHub, tempRoot } from '../shf-m14/fleet-harness';

/** The width and height a PNG declares in its IHDR chunk (bytes 16–23). */
function pngSize(bytes: Buffer): { width: number; height: number } {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  if (!bytes.subarray(0, 8).equals(signature)) throw new Error('not a PNG');
  return { width: bytes.readUInt32BE(16), height: bytes.readUInt32BE(20) };
}

/** The paths of every response in the app's caches. */
async function cachedPaths(page: Page): Promise<string[]> {
  return page.evaluate(async () => {
    const paths: string[] = [];
    for (const name of await caches.keys()) {
      const cache = await caches.open(name);
      for (const request of await cache.keys()) paths.push(new URL(request.url).pathname);
    }
    return paths;
  });
}

async function withHub(name: string, body: (hub: Hub, log: TestLog) => Promise<void>) {
  const log = new TestLog(name, 'phone-pwa');
  const root = tempRoot('phone-pwa');
  let hub: Hub | undefined;
  try {
    hub = await startHub(root, log);
    await body(hub, log);
  } finally {
    await hub?.proc.stop();
    removeRoot(root);
  }
}

test('phn_m1_installability_e2e', async ({ page, context, browserName }) => {
  await withHub('phn_m1_installability_e2e', async (hub, log) => {
    const base = hub.restBase;

    // The manifest, as the browser fetches it.
    const manifestResponse = await page.request.get(`${base}/manifest.webmanifest`);
    expect(manifestResponse.status()).toBe(200);
    expect(manifestResponse.headers()['content-type']).toBe('application/manifest+json');
    const manifest = await manifestResponse.json();
    log.record(`manifest: ${JSON.stringify(manifest)}`);
    expect(manifest).toMatchObject({
      id: '/',
      start_url: '/',
      scope: '/',
      display: 'standalone',
      name: 'Agent Harbor',
      short_name: 'Harbor',
    });
    expect(manifest.theme_color).toMatch(/^#[0-9A-Fa-f]{6}$/);
    expect(manifest.background_color).toMatch(/^#[0-9A-Fa-f]{6}$/);
    for (const purpose of ['any', 'maskable']) {
      for (const size of [192, 512]) {
        const icon = manifest.icons.find(
          (i: any) => i.purpose === purpose && i.sizes === `${size}x${size}`,
        );
        expect(icon, `${purpose} ${size}px icon`).toBeTruthy();
        const response = await page.request.get(`${base}${icon.src}`);
        expect(response.status(), icon.src).toBe(200);
        expect(response.headers()['content-type']).toBe('image/png');
        expect(pngSize(await response.body())).toEqual({ width: size, height: size });
      }
    }
    const note = manifest.shortcuts.find((s: any) => s.name === 'New voice note');
    expect(note?.url).toBe('/notes/new?source=shortcut');
    expect(manifest.shortcuts.find((s: any) => s.name === 'Inbox')?.url).toBe('/inbox');

    // The document links them.
    await page.goto(`${base}/`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('link[rel="manifest"]')).toHaveAttribute(
      'href',
      '/manifest.webmanifest',
    );
    await expect(page.locator('meta[name="theme-color"]')).toHaveAttribute(
      'content',
      manifest.theme_color,
    );
    const touchIcon = await page.locator('link[rel="apple-touch-icon"]').getAttribute('href');
    const touchResponse = await page.request.get(`${base}${touchIcon}`);
    expect(touchResponse.status()).toBe(200);
    expect(pngSize(await touchResponse.body())).toEqual({ width: 180, height: 180 });

    // The service worker registers for the whole app and takes control. The
    // signed-out app navigates to its sign-in page right after load, which
    // destroys the page's script context; an evaluate caught by that is
    // retried rather than failed.
    const settled = <T>(fn: () => Promise<T> | T) => page.evaluate(fn).catch(() => null);
    await expect
      .poll(() => settled(async () => (await navigator.serviceWorker.ready).scope), {
        timeout: 60_000,
      })
      .toBe(`${base}/`);
    await expect
      .poll(() => settled(() => navigator.serviceWorker.controller !== null), { timeout: 60_000 })
      .toBe(true);
    await page.waitForLoadState('networkidle');
    const cached = await cachedPaths(page);
    log.record(`cached: ${cached.join(' ')}`);
    expect(cached).toContain('/index.html');
    expect(cached).toContain('/manifest.js');
    expect(cached.some(p => p.endsWith('.js') && p.startsWith('/assets/'))).toBe(true);

    // Offline, the shell still opens from the cache. Checked in Chromium only:
    // Playwright's WebKit fails the offline reload of a worker-controlled page
    // with "WebKit encountered an internal error" (seen 2026-11-27, Playwright
    // 1.59.1, webkit-2248), before any app code runs, and a related WebKit bug
    // reports a worker stuck on an offline reload
    // (https://bugs.webkit.org/show_bug.cgi?id=182874). The offline shell on a
    // real iPhone is part of the real-device run (PHN-M6).
    if (browserName !== 'chromium') return;
    await context.setOffline(true);
    try {
      const response = await page.reload({ waitUntil: 'domcontentloaded' });
      // Playwright reports a worker-served response reliably in Chromium only;
      // in WebKit the title and #app below show it, since the browser's own
      // offline page has neither.
      if (browserName === 'chromium') {
        expect(response?.fromServiceWorker(), 'the offline document comes from the worker').toBe(
          true,
        );
      }
      await expect(page).toHaveTitle('Agent Harbor');
      await expect(page.locator('#app')).toBeAttached();
      // An API request is never answered from a cache: offline, it fails.
      const apiOffline = await page.evaluate(async () => {
        try {
          await fetch('/api/v1/healthz', { cache: 'no-store' });
          return 'answered';
        } catch {
          return 'failed';
        }
      });
      expect(apiOffline).toBe('failed');
    } finally {
      await context.setOffline(false);
    }

    // Online again, API responses still never reach a cache.
    await page.evaluate(() => fetch('/api/v1/healthz'));
    const after = await cachedPaths(page);
    expect(after.filter(p => p.startsWith('/api/') || p.startsWith('/.well-known/'))).toEqual([]);
  });
});

test('phn_m1_permissions_policy', async ({ page, browserName }) => {
  await withHub('phn_m1_permissions_policy', async (hub, log) => {
    const response = await page.goto(`${hub.restBase}/`, { waitUntil: 'domcontentloaded' });
    const policy = response?.headers()['permissions-policy'];
    log.record(`permissions-policy: ${policy}`);
    expect(policy).toBe('camera=(), microphone=(self), geolocation=()');

    // Chromium exposes how it applied the policy; WebKit does not, so on the
    // iPhone the header above is the check.
    if (browserName === 'chromium') {
      const allowed = await page.evaluate(() => {
        const fp = (document as any).featurePolicy;
        return {
          self: fp.allowsFeature('microphone'),
          otherOrigin: fp.allowsFeature('microphone', 'https://other-origin.example'),
          camera: fp.allowsFeature('camera'),
        };
      });
      expect(allowed).toEqual({ self: true, otherOrigin: false, camera: false });
    }
  });
});
