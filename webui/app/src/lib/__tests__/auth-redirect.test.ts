/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the central unauthenticated-response handling.
 *
 * These pin the rules the production failure needed: a 401 navigates to sign-in,
 * it navigates exactly once for a burst of parallel 401s, it never navigates
 * away from the sign-in page itself (where 401 means "wrong password"), and a
 * `next` parameter can only ever name a same-document path.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  LOGIN_ROUTE,
  createAuthAwareFetch,
  getLoginRedirectPolicy,
  isSafeRedirectPath,
  isTopLevelBrowsingContext,
  isUnauthorizedError,
  loginRedirectTarget,
  redirectToLogin,
  resetLoginRedirectLatch,
  resolvePostLoginTarget,
  setHostedLoginRedirectEnabled,
  shouldRedirectToLogin,
} from '../auth-redirect';

const originalLocation = window.location;

/** Replaces `window.location` with a recorder; jsdom cannot really navigate. */
function stubLocation(pathname: string, search = ''): ReturnType<typeof vi.fn> {
  const replace = vi.fn();
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: { pathname, search, replace },
  });
  return replace;
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const originalSelf = window.self;

/**
 * Makes the document look like a frame inside another page.
 *
 * `window.top` is non-configurable in jsdom, so `self` is the side that moves;
 * the production check compares the two for identity, and a mismatch is exactly
 * what a framed document reports.
 */
function stubEmbeddedInFrame(): void {
  Object.defineProperty(window, 'self', { configurable: true, value: { name: 'inner-frame' } });
}

// Unless a case says otherwise it models a hosted deployment: the only one with a
// sign-in page to redirect to (see `LoginRedirectPolicy`).
beforeEach(() => {
  setHostedLoginRedirectEnabled(true);
});

afterEach(() => {
  Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
  Object.defineProperty(window, 'self', { configurable: true, value: originalSelf });
  resetLoginRedirectLatch();
});

describe('isUnauthorizedError', () => {
  it('recognises an API error carrying HTTP 401', () => {
    expect(isUnauthorizedError({ name: 'ApiClientError', status: 401 })).toBe(true);
  });

  it('does not treat other API failures as unauthenticated', () => {
    expect(isUnauthorizedError({ name: 'ApiClientError', status: 403 })).toBe(false);
    expect(isUnauthorizedError({ name: 'ApiClientError', status: 500 })).toBe(false);
  });

  it('ignores values that carry no status', () => {
    expect(isUnauthorizedError(new Error('boom'))).toBe(false);
    expect(isUnauthorizedError('401')).toBe(false);
    expect(isUnauthorizedError(null)).toBe(false);
    expect(isUnauthorizedError(undefined)).toBe(false);
  });
});

describe('loginRedirectTarget', () => {
  it('uses the bare login route for the dashboard root', () => {
    expect(loginRedirectTarget('/')).toBe(LOGIN_ROUTE);
  });

  it('records any other location in an encoded next parameter', () => {
    expect(loginRedirectTarget('/tasks/abc?tab=diff')).toBe(
      `${LOGIN_ROUTE}?next=%2Ftasks%2Fabc%3Ftab%3Ddiff`,
    );
  });
});

describe('shouldRedirectToLogin', () => {
  it('redirects from application routes', () => {
    expect(shouldRedirectToLogin('/')).toBe(true);
    expect(shouldRedirectToLogin('/admin/revenue')).toBe(true);
  });

  it('never redirects away from a page reachable while signed out', () => {
    expect(shouldRedirectToLogin('/auth/login')).toBe(false);
    expect(shouldRedirectToLogin('/auth/signup')).toBe(false);
    expect(shouldRedirectToLogin('/auth/reset-password')).toBe(false);
  });
});

describe('redirectToLogin', () => {
  it('replaces the current document with the login route', () => {
    const replace = stubLocation('/');

    expect(redirectToLogin()).toBe(true);
    expect(replace).toHaveBeenCalledWith(LOGIN_ROUTE);
  });

  it('preserves the denied location, including its query', () => {
    const replace = stubLocation('/tasks/abc', '?tab=diff');

    redirectToLogin();

    expect(replace).toHaveBeenCalledWith(`${LOGIN_ROUTE}?next=%2Ftasks%2Fabc%3Ftab%3Ddiff`);
  });

  it('navigates once for a burst of unauthenticated responses', () => {
    const replace = stubLocation('/');

    expect(redirectToLogin()).toBe(true);
    expect(redirectToLogin()).toBe(false);
    expect(redirectToLogin()).toBe(false);

    expect(replace).toHaveBeenCalledTimes(1);
  });

  it('does not navigate when already on the login page', () => {
    const replace = stubLocation('/auth/login');

    expect(redirectToLogin()).toBe(false);
    expect(replace).not.toHaveBeenCalled();
  });

  it('does not navigate when the document is embedded in a frame', () => {
    // Replacing the location of an embedded document replaces the EMBEDDER's
    // frame content. A host page must not have the panel it is showing yanked to
    // a sign-in form because one inner request was unauthenticated.
    const replace = stubLocation('/');
    stubEmbeddedInFrame();

    expect(redirectToLogin()).toBe(false);
    expect(replace).not.toHaveBeenCalled();
  });

  it('leaves the latch unspent when it declines, so a later eligible 401 still navigates', () => {
    const framedReplace = stubLocation('/');
    stubEmbeddedInFrame();
    expect(redirectToLogin()).toBe(false);
    expect(framedReplace).not.toHaveBeenCalled();

    // Same document, now top-level (the embed case above must not have consumed
    // the once-per-document budget).
    Object.defineProperty(window, 'self', { configurable: true, value: originalSelf });
    const topLevelReplace = stubLocation('/');

    expect(redirectToLogin()).toBe(true);
    expect(topLevelReplace).toHaveBeenCalledWith(LOGIN_ROUTE);
  });
});

describe('isTopLevelBrowsingContext', () => {
  it('is true when the window is its own top', () => {
    const view = { top: undefined as unknown, self: undefined as unknown };
    view.top = view;
    view.self = view;

    expect(isTopLevelBrowsingContext(view)).toBe(true);
  });

  it('is false when top is a different window', () => {
    const inner = { name: 'inner' };
    const outer = { name: 'outer' };

    expect(isTopLevelBrowsingContext({ top: outer, self: inner })).toBe(false);
  });

  it('treats a context that refuses the top access as embedded', () => {
    // A hardened or sandboxed context can throw on the access itself. Something
    // that cannot prove it is top-level does not get to navigate.
    const view = {
      get top(): unknown {
        throw new DOMException('Blocked a frame from accessing a cross-origin frame.');
      },
      self: {},
    };

    expect(isTopLevelBrowsingContext(view)).toBe(false);
  });

  it('reads the ambient window when given no view', () => {
    expect(isTopLevelBrowsingContext()).toBe(true);

    stubEmbeddedInFrame();
    expect(isTopLevelBrowsingContext()).toBe(false);
  });
});

describe('createAuthAwareFetch', () => {
  it('starts the login redirect for an unauthenticated response', async () => {
    const replace = stubLocation('/');
    const authAwareFetch = createAuthAwareFetch(async () =>
      jsonResponse(401, { title: 'Unauthorized' }),
    );

    const response = await authAwareFetch('/api/v1/sessions');

    expect(replace).toHaveBeenCalledWith(LOGIN_ROUTE);
    // The response is handed back untouched so the REST client still produces
    // its normal typed rejection for the caller.
    expect(response.status).toBe(401);
    await expect(response.json()).resolves.toEqual({ title: 'Unauthorized' });
  });

  it('navigates once when the whole first paint 401s in parallel', async () => {
    const replace = stubLocation('/');
    const authAwareFetch = createAuthAwareFetch(async () => jsonResponse(401, {}));

    await Promise.all([
      authAwareFetch('/api/v1/sessions'),
      authAwareFetch('/api/v1/drafts'),
      authAwareFetch('/api/v1/tasks'),
      authAwareFetch('/api/v1/agents'),
      authAwareFetch('/api/v1/executors/summary'),
      authAwareFetch('/api/v1/user/me'),
    ]);

    expect(replace).toHaveBeenCalledTimes(1);
  });

  it('leaves successful and non-auth failures alone', async () => {
    const replace = stubLocation('/');
    const authAwareFetch = createAuthAwareFetch(async (input: RequestInfo | URL) =>
      String(input).includes('boom') ? jsonResponse(500, {}) : jsonResponse(200, { items: [] }),
    );

    await authAwareFetch('/api/v1/sessions');
    await authAwareFetch('/api/v1/boom');

    expect(replace).not.toHaveBeenCalled();
  });

  it('still surfaces the unauthorized response when embedded, without navigating', async () => {
    const replace = stubLocation('/');
    stubEmbeddedInFrame();
    const authAwareFetch = createAuthAwareFetch(async () =>
      jsonResponse(401, { title: 'Unauthorized' }),
    );

    const response = await authAwareFetch('/api/v1/sessions');

    // The 401 is not swallowed to compensate: the caller's own handling and the
    // application error boundary present it, the host page is left alone.
    expect(response.status).toBe(401);
    await expect(response.json()).resolves.toEqual({ title: 'Unauthorized' });
    expect(replace).not.toHaveBeenCalled();
  });

  it('does not redirect when the login form itself is rejected', async () => {
    // Wrong credentials answer 401. Redirecting would reload the page and throw
    // away the inline "Invalid credentials" message the viewer needs to see.
    const replace = stubLocation('/auth/login');
    const authAwareFetch = createAuthAwareFetch(async () =>
      jsonResponse(401, { title: 'Invalid credentials' }),
    );

    await authAwareFetch('/api/v1/auth/signin');

    expect(replace).not.toHaveBeenCalled();
  });

  it('resolves the ambient fetch per request', async () => {
    // The API client is a module singleton created at import time, so a captured
    // fetch would pin whatever existed then — including in tests that stub it.
    const replace = stubLocation('/');
    const authAwareFetch = createAuthAwareFetch();
    const stub = vi.fn(async () => jsonResponse(401, {}));
    vi.stubGlobal('fetch', stub);

    try {
      await authAwareFetch('/api/v1/sessions');
    } finally {
      vi.unstubAllGlobals();
    }

    expect(stub).toHaveBeenCalledTimes(1);
    expect(replace).toHaveBeenCalledWith(LOGIN_ROUTE);
  });
});

describe('login redirect policy', () => {
  // Local mode (`ah webui` in a browser, and the Electron app that loads it) has
  // no hosted sign-in: `/auth/login` renders only the upgrade panel there, and a
  // 401 means something else. Sending a local viewer there would strand them.

  it('never navigates when the deployment has no hosted sign-in', async () => {
    resetLoginRedirectLatch();
    setHostedLoginRedirectEnabled(false);
    const replace = stubLocation('/tasks/abc');
    const authAwareFetch = createAuthAwareFetch(async () =>
      jsonResponse(401, { title: 'Unauthorized' }),
    );

    const response = await authAwareFetch('/api/v1/sessions');

    expect(redirectToLogin()).toBe(false);
    expect(replace).not.toHaveBeenCalled();
    // The 401 still reaches the caller unchanged.
    expect(response.status).toBe(401);
  });

  it('defers a 401 seen before capabilities resolve, then redirects in hosted mode', async () => {
    resetLoginRedirectLatch();
    expect(getLoginRedirectPolicy()).toBe('unknown');
    const replace = stubLocation('/');
    const authAwareFetch = createAuthAwareFetch(async () => jsonResponse(401, {}));

    await authAwareFetch('/api/v1/sessions');
    await authAwareFetch('/api/v1/drafts');
    expect(replace).not.toHaveBeenCalled();

    setHostedLoginRedirectEnabled(true);

    expect(replace).toHaveBeenCalledTimes(1);
    expect(replace).toHaveBeenCalledWith(LOGIN_ROUTE);
  });

  it('drops a deferred 401 once capabilities report local mode', async () => {
    resetLoginRedirectLatch();
    const replace = stubLocation('/');
    const authAwareFetch = createAuthAwareFetch(async () => jsonResponse(401, {}));

    await authAwareFetch('/api/v1/sessions');
    setHostedLoginRedirectEnabled(false);
    expect(replace).not.toHaveBeenCalled();

    // A later switch to hosted (not a real transition, but the pending request
    // must not survive it) navigates only on a fresh 401.
    setHostedLoginRedirectEnabled(true);
    expect(replace).not.toHaveBeenCalled();
  });
});

describe('isSafeRedirectPath', () => {
  it('accepts same-document absolute paths', () => {
    expect(isSafeRedirectPath('/tasks/abc?tab=diff')).toBe(true);
  });

  it('rejects anything that could name another origin', () => {
    expect(isSafeRedirectPath('//evil.example/phish')).toBe(false);
    expect(isSafeRedirectPath('https://evil.example/phish')).toBe(false);
    expect(isSafeRedirectPath('/evil example')).toBe(false);
    expect(isSafeRedirectPath(String.raw`/\evil.example`)).toBe(false);
    expect(isSafeRedirectPath('tasks')).toBe(false);
    expect(isSafeRedirectPath(undefined)).toBe(false);
  });
});

describe('resolvePostLoginTarget', () => {
  it('returns the viewer to the page that denied them', () => {
    expect(resolvePostLoginTarget('/', '/tasks/abc')).toBe('/tasks/abc');
  });

  it('keeps a more specific destination such as invite acceptance', () => {
    expect(resolvePostLoginTarget('/auth/invite/token-1', '/tasks/abc')).toBe(
      '/auth/invite/token-1',
    );
  });

  it('falls back to the dashboard for an unusable next parameter', () => {
    expect(resolvePostLoginTarget('/', '//evil.example')).toBe('/');
    expect(resolvePostLoginTarget('/', undefined)).toBe('/');
  });
});
