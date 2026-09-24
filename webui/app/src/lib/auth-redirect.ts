/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Central unauthenticated-response handling for the WebUI browser client.
 *
 * WHY THIS IS CENTRAL: every dashboard surface reads the API on first paint
 * (sessions, drafts, tasks, agents, the executor badge, the current user), and a
 * signed-out visitor gets HTTP 401 from all of them at once. Handling that per
 * caller means every new caller is a fresh chance to ship an unhandled
 * rejection into SolidStart's client error boundary — which is exactly the
 * production failure this module exists to prevent ("Uncaught Client Exception"
 * on `https://agent-harbor.com/` while signed out). So the rule is applied once,
 * in the transport: a 401 sends the browser to the login route.
 *
 * It deliberately does NOT swallow the error. The request still rejects with the
 * usual `ApiClientError`, so genuine authenticated error reporting (toasts,
 * per-route fallbacks) is unchanged; the redirect is an additional effect, and
 * `AppErrorBoundary` renders the interim state instead of a crash page.
 * Server-side rendering is untouched: SSR has no browser to navigate.
 */

/** The route that hosts the sign-in form. */
export const LOGIN_ROUTE = '/auth/login';

/**
 * Route prefix whose pages are reachable while signed out.
 *
 * A 401 from a page under this prefix must NOT trigger a redirect: the login
 * form itself receives 401 for wrong credentials, and redirecting there would
 * reload the page and discard the inline "Invalid credentials" message (and, on
 * a slow network, loop).
 */
const PUBLIC_AUTH_PREFIX = '/auth/';

/**
 * Whether a redirect has already been started for this document.
 *
 * A signed-out first paint produces a burst of parallel 401s; the redirect must
 * happen once. `window.location.replace()` does not settle synchronously, so
 * without the latch every 401 in the burst would re-issue navigation.
 */
let loginRedirectStarted = false;

/**
 * Clears the once-per-document redirect latch.
 *
 * Exists for tests, which exercise many independent "first load" scenarios in
 * one jsdom document. Production code has no reason to call it.
 */
export function resetLoginRedirectLatch(): void {
  loginRedirectStarted = false;
}

/**
 * Whether an unknown thrown value reports an unauthenticated API response.
 *
 * Structural rather than `instanceof ApiClientError`: the value may have crossed
 * a module boundary (the app aliases the REST client to source, tests substitute
 * their own error classes) and the only thing that matters is the HTTP status it
 * carries.
 */
export function isUnauthorizedError(error: unknown): boolean {
  if (typeof error !== 'object' || error === null) {
    return false;
  }
  const status = (error as { status?: unknown }).status;
  return status === 401;
}

/**
 * Whether a 401 observed while on `path` should redirect to the login route.
 *
 * Pages under {@link PUBLIC_AUTH_PREFIX} are excluded — see the constant.
 */
export function shouldRedirectToLogin(path: string): boolean {
  return !path.startsWith(PUBLIC_AUTH_PREFIX);
}

/**
 * Builds the login URL for a viewer who was denied at `currentPath`.
 *
 * The original location is preserved in `next` so sign-in can return there; `/`
 * is omitted because it is the login page's own default landing target.
 */
export function loginRedirectTarget(currentPath: string): string {
  if (!currentPath || currentPath === '/') {
    return LOGIN_ROUTE;
  }
  return `${LOGIN_ROUTE}?next=${encodeURIComponent(currentPath)}`;
}

/** Code point of a space; everything at or below it is whitespace or control. */
const SPACE_CODE_POINT = 32;
/** Code point of a backslash. */
const BACKSLASH_CODE_POINT = 92;

/**
 * Whether `next` is a safe post-login destination.
 *
 * Only same-document absolute paths are accepted. `//evil.example` and
 * `https://evil.example` are rejected: a `next` parameter that could name
 * another origin is an open redirect, and it arrives from the URL bar.
 * Whitespace, control characters and backslashes are rejected too — they are how
 * origin escapes get smuggled past a leading-slash check.
 */
export function isSafeRedirectPath(next: string | undefined): next is string {
  if (!next || !next.startsWith('/') || next.startsWith('//')) {
    return false;
  }
  for (let index = 0; index < next.length; index += 1) {
    const code = next.charCodeAt(index);
    if (code <= SPACE_CODE_POINT || code === BACKSLASH_CODE_POINT) {
      return false;
    }
  }
  return true;
}

/**
 * Resolves where a successful sign-in should land.
 *
 * The sign-in page asks for its own default target (`/`, or an invite
 * acceptance path). An explicit, validated `next` overrides only the plain
 * dashboard default, so the invite flow keeps priority.
 */
export function resolvePostLoginTarget(requestedPath: string, next: string | undefined): string {
  if (requestedPath !== '/') {
    return requestedPath;
  }
  return isSafeRedirectPath(next) ? next : requestedPath;
}

/**
 * The window identity {@link isTopLevelBrowsingContext} compares.
 *
 * Narrower than `Window` so a test can supply a view whose `top` getter throws,
 * which is the one case a real jsdom window cannot be made to reproduce
 * (`window.top` is non-configurable there).
 */
interface BrowsingContextView {
  readonly top: unknown;
  readonly self: unknown;
}

/**
 * Whether this document IS the whole browsing context, rather than a frame
 * inside someone else's page.
 *
 * Navigating on a 401 is only ever the right move at the top level. Embedded,
 * `location.replace` replaces the EMBEDDER's frame content: a host page that
 * embeds Agent Harbor would have the panel it is showing yanked to a sign-in
 * form because one inner request was unauthenticated, and the host never asked
 * for that. This repo has already ruled on the question for the third-party
 * embed (`js-libs/embed-protocol/src/framed-reauth.ts`): framed consent is
 * dropped in favour of top-level, and the platform mints no framed challenge.
 * An embedded 401 therefore just propagates — the caller's own handling and
 * `AppErrorBoundary` present it, and the manual "Sign in" link stays available.
 *
 * Identity comparison only: no property of a cross-origin `top` is read, so
 * nothing here can leak or throw a `SecurityError` on a normal embed. A
 * hardened or sandboxed context can still refuse the `top` access itself, and a
 * context that cannot prove it is top-level is treated as embedded.
 */
export function isTopLevelBrowsingContext(view?: BrowsingContextView): boolean {
  const target =
    view ??
    (typeof window === 'undefined' ? undefined : (window as unknown as BrowsingContextView));
  if (!target) {
    return false;
  }
  try {
    return target.top === target.self;
  } catch {
    return false;
  }
}

/** The browser location surface {@link redirectToLogin} needs. */
interface RedirectLocation {
  pathname: string;
  search?: string;
  replace: (url: string) => void;
}

function currentLocation(): RedirectLocation | undefined {
  if (typeof window === 'undefined') {
    return undefined;
  }
  const location = window.location as unknown as RedirectLocation | undefined;
  if (!location || typeof location.replace !== 'function') {
    return undefined;
  }
  return location;
}

/**
 * Sends the browser to the login route, at most once per document.
 *
 * `replace` rather than `assign` so the signed-out page does not become a
 * history entry the back button returns to.
 *
 * Declines in three cases, each leaving the latch unspent so a later eligible
 * 401 can still navigate: there is no navigable browser, the document is already
 * on a page reachable while signed out, or the document is embedded in a frame
 * (see {@link isTopLevelBrowsingContext}).
 *
 * @returns whether this call started the navigation.
 */
export function redirectToLogin(): boolean {
  if (loginRedirectStarted) {
    return false;
  }

  const location = currentLocation();
  if (!location) {
    return false;
  }

  if (!isTopLevelBrowsingContext()) {
    return false;
  }

  const path = location.pathname || '/';
  if (!shouldRedirectToLogin(path)) {
    return false;
  }

  loginRedirectStarted = true;
  location.replace(loginRedirectTarget(`${path}${location.search ?? ''}`));
  return true;
}

/**
 * Wraps `fetch` so every 401 from the API starts the login redirect.
 *
 * The response is returned untouched, so the REST client still produces its
 * normal typed rejection and nothing downstream changes shape.
 *
 * `baseFetch` is optional and the ambient `fetch` is resolved per request rather
 * than captured once: the client is a module singleton created at import time,
 * so capturing would pin whatever `fetch` existed then — pinning the global also
 * detaches it from `window`, which browsers reject as an illegal invocation.
 */
export function createAuthAwareFetch(baseFetch?: typeof fetch): typeof fetch {
  return async (...args: Parameters<typeof fetch>): Promise<Response> => {
    const response = baseFetch ? await baseFetch(...args) : await fetch(...args);
    if (response.status === 401) {
      redirectToLogin();
    }
    return response;
  };
}
