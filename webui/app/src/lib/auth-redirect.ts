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

import { fetchWebSession, type WebSessionStatus } from './webui-session';

/** The route that hosts the hosted platform's sign-in form. */
export const LOGIN_ROUTE = '/auth/login';

/** The single-user hub's password sign-in page (`specs/WebUI-PRD.md`, WSIGN-AREQ1). */
export const PASSWORD_SIGN_IN_ROUTE = '/auth/password';

/** The single-user hub's passkey sign-in page, for a hub in `passkey` mode. */
export const PASSKEY_SIGN_IN_ROUTE = '/auth/passkey';

/**
 * Where a 401 sends the viewer: {@link LOGIN_ROUTE} on the hosted platform, the
 * hub's own sign-in page on a single-user hub that requires sign-in
 * ({@link enableSingleUserLoginRedirect}).
 */
let loginRoute: string = LOGIN_ROUTE;

/** The sign-in page a 401 currently sends the viewer to. */
export function getLoginRoute(): string {
  return loginRoute;
}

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
 * Whether this deployment has a sign-in page to send a viewer to.
 *
 * Hosted auth does (`isHostedAuthEnabled` in `PlatformContext`), and so does a
 * single-user hub that reports `required: true` (WSIGN-AREQ1): its target is
 * the hub's own password or passkey page, not `/auth/login`. Any other local
 * server — `ah webui` on a workstation, and the Electron app, which loads that
 * same server — has no sign-in page: `/auth/login` is wrapped in
 * `PlatformOnly feature="auth"` and renders the upgrade panel there, and a 401
 * means something else (a data endpoint missing its UI credential). Navigating
 * a local viewer there on a 401 would replace the page they were on with a
 * dead end.
 *
 * - `unknown`: capabilities have not resolved yet. A redirect requested now is
 *   deferred and performed once the provider reports a sign-in page.
 * - `enabled`: hosted auth or a hub that requires sign-in; a 401 redirects to
 *   {@link getLoginRoute}.
 * - `disabled`: no sign-in page; a 401 never navigates.
 */
export type LoginRedirectPolicy = 'unknown' | 'enabled' | 'disabled';

let loginRedirectPolicy: LoginRedirectPolicy = 'unknown';

/** Whether a redirect was requested while the policy was still `unknown`. */
let loginRedirectPending = false;

/** Asks the hub whether this browser's web session is live. */
export type WebSessionCheck = () => Promise<WebSessionStatus>;

/**
 * On a single-user hub, how a 401 is confirmed before it navigates; `null` on
 * every other deployment, where a 401 navigates at once as before.
 *
 * WHY: the hub admits its sign-in cookie on a request that is not GET or HEAD
 * only with `Sec-Fetch-Site: same-origin` (specs/Self-Hosted-Fleet.md § 3.9),
 * and a browser sends that header only to a potentially trustworthy origin
 * (HTTPS or localhost;
 * <https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header>). On a hub
 * served over plain HTTP every cookie mutation, such as the task page's viewing
 * heartbeat, is therefore refused with 401 while the session is live. That 401
 * means "this request was refused", not "you are signed out": sending the
 * operator to the password page would not help (the next mutation is refused
 * the same way) and asked for the password on every task page (2026-11-14).
 * So a 401 navigates only once `GET /api/v1/auth/webui/session` does not report
 * a live session (WSIGN-AREQ1 sends a *signed-out* visit to sign-in).
 */
let webSessionCheck: WebSessionCheck | null = null;

/** The session check in flight, shared by a burst of parallel 401s. */
let webSessionCheckInFlight: Promise<WebSessionStatus> | null = null;

/**
 * How long a `signed-in` answer stands for later 401s. On a plain-HTTP hub the
 * viewing heartbeat is refused every 20 s per visible task tab; without this,
 * each refusal would ask the hub again (and slide a kept session's cookie).
 * A signed-out or unknown answer is never kept: it navigates.
 */
export const LIVE_SESSION_ANSWER_TTL_MS = 60_000;

/** The last `signed-in` answer and when it came (`Date.now()`), if any. */
let liveSessionAnswer: { status: WebSessionStatus; at: number } | null = null;

/** The current {@link LoginRedirectPolicy}. */
export function getLoginRedirectPolicy(): LoginRedirectPolicy {
  return loginRedirectPolicy;
}

/**
 * Records whether this deployment uses hosted sign-in. `PlatformProvider` calls
 * it once capabilities resolve. Enabling it performs a redirect that a 401
 * requested while the answer was still unknown; disabling drops it.
 */
export function setHostedLoginRedirectEnabled(enabled: boolean): void {
  loginRoute = LOGIN_ROUTE;
  webSessionCheck = null;
  applyLoginRedirectPolicy(enabled);
}

/**
 * Turns the redirect on for a single-user hub that requires sign-in
 * (`required: true` from `GET /api/v1/auth/webui/sign-in`, WSIGN-AREQ1), with
 * `route` (the password or the passkey page) as its target. `PlatformProvider`
 * calls it, instead of {@link setHostedLoginRedirectEnabled}, once it knows. A
 * redirect requested while that was unknown is performed now, after the same
 * session check every later 401 gets (see {@link webSessionCheck}).
 *
 * @param checkSession how a 401 is confirmed; the hub's session route by
 *   default, replaceable so tests need not stub the global `fetch`.
 */
export function enableSingleUserLoginRedirect(
  route: string,
  checkSession: WebSessionCheck = fetchWebSession,
): void {
  loginRoute = route;
  webSessionCheck = checkSession;
  applyLoginRedirectPolicy(true);
}

function applyLoginRedirectPolicy(enabled: boolean): void {
  loginRedirectPolicy = enabled ? 'enabled' : 'disabled';
  const pending = loginRedirectPending;
  loginRedirectPending = false;
  if (enabled && pending) {
    void handleUnauthorized();
  }
}

/**
 * Clears the once-per-document redirect latch and forgets the redirect policy.
 *
 * Exists for tests, which exercise many independent "first load" scenarios in
 * one jsdom document. Production code has no reason to call it.
 */
export function resetLoginRedirectLatch(): void {
  loginRedirectStarted = false;
  loginRedirectPolicy = 'unknown';
  loginRedirectPending = false;
  loginRoute = LOGIN_ROUTE;
  webSessionCheck = null;
  webSessionCheckInFlight = null;
  liveSessionAnswer = null;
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
 * The original location (path, query and fragment) is preserved in `next` so
 * sign-in can return there; `/` is omitted because it is the login page's own
 * default landing target.
 */
export function loginRedirectTarget(currentPath: string): string {
  if (!currentPath || currentPath === '/') {
    return loginRoute;
  }
  return `${loginRoute}?next=${encodeURIComponent(currentPath)}`;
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
  hash?: string;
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
 * Declines in these cases, each leaving the latch unspent so a later eligible
 * 401 can still navigate: the deployment has no hosted sign-in (see
 * {@link LoginRedirectPolicy}; while that is still unknown the request is
 * deferred until it resolves), there is no navigable browser, the document is
 * already on a page reachable while signed out, or the document is embedded in
 * a frame (see {@link isTopLevelBrowsingContext}).
 *
 * @returns whether this call started the navigation.
 */
export function redirectToLogin(): boolean {
  if (loginRedirectStarted) {
    return false;
  }

  if (loginRedirectPolicy === 'disabled') {
    return false;
  }
  if (loginRedirectPolicy === 'unknown') {
    loginRedirectPending = true;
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
  location.replace(loginRedirectTarget(`${path}${location.search ?? ''}${location.hash ?? ''}`));
  return true;
}

/**
 * This browser's web session as the hub reports it (`GET
 * /api/v1/auth/webui/session`), asked once for every caller at a time: a burst
 * of 401s, a 401 replayed when capabilities resolve, and `PlatformContext`'s
 * own start-up check share one request. A `signed-in` answer is reused for
 * {@link LIVE_SESSION_ANSWER_TTL_MS}; any other answer is asked afresh. A
 * check that throws is `unknown`. Off a single-user hub (no check configured)
 * it asks the hub's route directly.
 */
export function checkWebSession(): Promise<WebSessionStatus> {
  if (
    liveSessionAnswer !== null &&
    Date.now() - liveSessionAnswer.at < LIVE_SESSION_ANSWER_TTL_MS
  ) {
    return Promise.resolve(liveSessionAnswer.status);
  }
  if (webSessionCheckInFlight === null) {
    const check = webSessionCheck ?? fetchWebSession;
    const inFlight: Promise<WebSessionStatus> = check()
      .catch((): WebSessionStatus => ({ kind: 'unknown' }))
      .then(status => {
        liveSessionAnswer = status.kind === 'signed-in' ? { status, at: Date.now() } : null;
        return status;
      })
      .finally(() => {
        if (webSessionCheckInFlight === inFlight) webSessionCheckInFlight = null;
      });
    webSessionCheckInFlight = inFlight;
  }
  return webSessionCheckInFlight;
}

/**
 * Reacts to an unauthenticated response: starts the login redirect, except on
 * a single-user hub whose session is still live (see {@link webSessionCheck}).
 * On a hub the navigation, if any, follows the session check
 * ({@link checkWebSession}). A check that fails, or cannot tell, navigates:
 * the hub's sign-in page then says whether the hub can be reached (fail
 * closed, as before).
 *
 * @returns whether the session was found live, so nothing navigated and the
 *   401 refused only that request; `false` everywhere else.
 */
export function handleUnauthorized(): Promise<boolean> {
  if (webSessionCheck === null || loginRedirectPolicy !== 'enabled' || loginRedirectStarted) {
    redirectToLogin();
    return Promise.resolve(false);
  }
  return checkWebSession().then(status => {
    const live = status.kind === 'signed-in';
    if (!live) redirectToLogin();
    return live;
  });
}

/**
 * Wraps `fetch` so every 401 from the API starts the login redirect
 * ({@link handleUnauthorized}).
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
      void handleUnauthorized();
    }
    return response;
  };
}
