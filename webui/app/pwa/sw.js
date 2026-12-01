/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's service worker (specs/Phone-PWA.md § The Service Worker).
 *
 * This is the source; `scripts/build-csr.sh` writes `dist/client/sw.js` as
 * one line declaring `AH_SHELL`, then the page's note queue module bundled as
 * the global `AHNotes` (`src/lib/notes/note-queue.ts`), then this file. `AH_SHELL` is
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
 *   as without a worker;
 * - shows each push (specs/Phone-PWA.md § Push), closes the notification a
 *   `retract` names, and on a click takes the app to the push's URL;
 * - uploads the phone's queued notes on the page's Background Sync, also when
 *   the app is closed by then (§ Voice Notes on the Phone).
 *
 * A new bundle's worker waits until every window of the old one is closed (no
 * skipWaiting), so a page never runs against a shell from another build: the
 * new bundle activates on the next launch.
 *
 * References: https://www.w3.org/TR/service-workers/,
 * https://developer.mozilla.org/en-US/docs/Web/API/Service_Worker_API and
 * https://www.w3.org/TR/push-api/
 */

/* global AH_SHELL, AHNotes */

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

// ---------------------------------------------------------------------------
// Push (specs/Phone-PWA.md § Push)
// ---------------------------------------------------------------------------

/** Shown when a push is not the spec's shape: Chrome requires every push to
 * show a notification (`userVisibleOnly`), so a malformed one still shows
 * something plain rather than nothing. */
const FALLBACK_TITLE = 'Agent Harbor';
const NOTIFICATION_ICON = '/icons/icon-192.png';

/** The push's URL as a same-origin path, or `/`: a push never opens a page
 * on another origin, whatever it carries. */
function sameOriginPath(url) {
  if (typeof url !== 'string' || url === '') return '/';
  try {
    const parsed = new URL(url, self.location.origin);
    if (parsed.origin !== self.location.origin) return '/';
    return `${parsed.pathname}${parsed.search}${parsed.hash}`;
  } catch {
    return '/';
  }
}

/** The push payload `{v, kind, id, tag, title, body, url, actions?, badge?}`,
 * or null when the push is not that shape. */
function readPush(event) {
  if (!event.data) return null;
  let payload;
  try {
    payload = event.data.json();
  } catch {
    return null;
  }
  if (!payload || typeof payload !== 'object') return null;
  if (!['notification', 'call', 'retract'].includes(payload.kind)) return null;
  if (typeof payload.tag !== 'string' || typeof payload.title !== 'string') return null;
  return payload;
}

async function handlePush(event) {
  const push = readPush(event);
  if (!push) {
    await self.registration.showNotification(FALLBACK_TITLE, {
      body: 'Open the app to see what changed.',
      icon: NOTIFICATION_ICON,
      data: { id: null, kind: 'notification', url: '/' },
    });
    return;
  }
  if (push.kind === 'retract') {
    // How a call answered elsewhere stops showing on this phone.
    for (const shown of await self.registration.getNotifications({ tag: push.tag })) {
      shown.close();
    }
    return;
  }
  if (typeof push.badge === 'number' && 'setAppBadge' in self.navigator) {
    await self.navigator.setAppBadge(push.badge).catch(() => undefined);
  }
  const options = {
    body: typeof push.body === 'string' ? push.body : '',
    tag: push.tag,
    icon: NOTIFICATION_ICON,
    data: { id: push.id ?? null, kind: push.kind, url: sameOriginPath(push.url) },
    // A ringing call stays until it is answered, declined or retracted.
    requireInteraction: push.kind === 'call',
    renotify: push.kind === 'call',
  };
  // Answer / Decline on Android; iOS shows none and a tap opens the URL.
  if (Array.isArray(push.actions)) {
    options.actions = push.actions
      .filter(a => a && typeof a.action === 'string' && typeof a.title === 'string')
      .map(a => ({ action: a.action, title: a.title }));
  }
  await self.registration.showNotification(push.title, options);
}

self.addEventListener('push', event => {
  event.waitUntil(handlePush(event));
});

/**
 * A click on a notification: close it, and take the app to its URL, in an
 * open window of the app when there is one, else in a new one. An action
 * button (a call's Answer or Decline) opens the same URL for now; what each
 * action does is the call flow's (PHN-M3).
 */
async function openFromNotification(notification, _action) {
  notification.close();
  const path = (notification.data && notification.data.url) || '/';
  const target = new URL(path, self.location.origin).href;
  const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: false });
  const client = windows[0];
  if (client) {
    const navigated = await client.navigate(target).catch(() => null);
    // Focusing needs the click's user activation; without it, the window has
    // still moved.
    await (navigated ?? client).focus().catch(() => undefined);
    return;
  }
  await self.clients.openWindow(target);
}
self.openFromNotification = openFromNotification;

self.addEventListener('notificationclick', event => {
  event.waitUntil(openFromNotification(event.notification, event.action));
});

// ---------------------------------------------------------------------------
// Notes (specs/Phone-PWA.md § Voice Notes on the Phone)
// ---------------------------------------------------------------------------

// The page registers this sync when an upload leaves notes queued
// (src/lib/notes/background-upload.ts). The pass rejects while a note is kept
// for a retry, so the browser fires the sync again later.
self.addEventListener('sync', event => {
  if (event.tag !== AHNotes.NOTES_SYNC_TAG) return;
  event.waitUntil(
    AHNotes.uploadForBackgroundSync(AHNotes.createIndexedDbNoteStore(self.indexedDB)),
  );
});
