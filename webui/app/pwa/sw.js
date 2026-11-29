/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's service worker (specs/Phone-PWA.md § The Service Worker).
 *
 * This is the source; `scripts/build-csr.sh` writes `dist/client/sw.js` as
 * one line declaring `AH_SHELL` followed by this file. `AH_SHELL` is
 * `{ version, assets }`: the CSR bundle's hash, and the paths of the app
 * shell (`/index.html`, `/manifest.js` and the bundle's JS and CSS), each as
 * the server serves it under `/assets/`.
 *
 * What it does, and deliberately no more:
 * - caches the app shell, under a cache named after the bundle version, so the
 *   installed app opens without a network;
 * - never caches anything under `/api/` or `/.well-known/`: task and session
 *   data always come from the hub;
 * - answers a navigation from the network, and from the cached `index.html`
 *   only when the network fails, so sign-in redirects and fresh builds behave
 *   as without a worker.
 *
 * A new bundle's worker waits until every window of the old one is closed (no
 * skipWaiting), so a page never runs against a shell from another build: the
 * new bundle activates on the next launch.
 *
 * References: https://www.w3.org/TR/service-workers/ and
 * https://developer.mozilla.org/en-US/docs/Web/API/Service_Worker_API
 */

/* global AH_SHELL */

const SHELL_CACHE_PREFIX = 'ah-shell-';
const SHELL_CACHE = `${SHELL_CACHE_PREFIX}${AH_SHELL.version}`;
const SHELL_ASSETS = new Set(AH_SHELL.assets);

/** The path the shell is cached under: the Vinxi runtime asks for dynamic
 * chunks under `/_build/assets/…`, which the hub serves from `/assets/…`. */
function shellKey(pathname) {
  return pathname.startsWith('/_build/') ? pathname.slice('/_build'.length) : pathname;
}

/** Paths whose responses are never cached or answered from a cache. */
function isNetworkOnly(pathname) {
  return (
    pathname === '/api' ||
    pathname.startsWith('/api/') ||
    pathname === '/.well-known' ||
    pathname.startsWith('/.well-known/')
  );
}

self.addEventListener('install', event => {
  event.waitUntil(caches.open(SHELL_CACHE).then(cache => cache.addAll([...SHELL_ASSETS])));
});

self.addEventListener('activate', event => {
  event.waitUntil(
    (async () => {
      for (const name of await caches.keys()) {
        if (name.startsWith(SHELL_CACHE_PREFIX) && name !== SHELL_CACHE) {
          await caches.delete(name);
        }
      }
      // The first install takes control of the open page at once, so the
      // shell works offline without a reload.
      await self.clients.claim();
    })(),
  );
});

self.addEventListener('fetch', event => {
  const request = event.request;
  if (request.method !== 'GET') return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (isNetworkOnly(url.pathname)) return;

  if (request.mode === 'navigate') {
    event.respondWith(
      fetch(request).catch(async () => {
        const cached = await caches.match('/index.html', { cacheName: SHELL_CACHE });
        return cached ?? Response.error();
      }),
    );
    return;
  }

  const key = shellKey(url.pathname);
  if (SHELL_ASSETS.has(key)) {
    event.respondWith(
      caches.match(key, { cacheName: SHELL_CACHE }).then(cached => cached ?? fetch(request)),
    );
  }
});
