/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Regression test for the production failure a signed-out visitor saw at
 * `https://agent-harbor.com/`: the dashboard mounted without a session, every
 * listing rejected with HTTP 401, and the rejections escaped to SolidStart's
 * client error boundary, which rendered "Error | Uncaught Client Exception".
 *
 * These cases assemble the real thing — the real provider stack from `app.tsx`,
 * the real `(app)` layout with its hosted auth gate, the real dashboard route
 * (`dashboard.csr`, the variant `scripts/build-csr.sh` promotes for the deployed
 * static bundle), the real API client — and vary only the ambient `fetch`. The
 * invariant asserted in each: an unauthenticated first load sends the browser to
 * the sign-in route and renders NO crash state.
 */

import { Suspense } from 'solid-js';
import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route } from '@solidjs/router';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { AppErrorBoundary } from '../components/common/AppErrorBoundary';
import { BreadcrumbProvider } from '../contexts/BreadcrumbContext';
import { DraftProvider } from '../contexts/DraftContext';
import { FocusProvider } from '../contexts/FocusContext';
import { PlatformProvider } from '../contexts/PlatformContext';
import { SessionProvider } from '../contexts/SessionContext';
import { ThemeProvider } from '../contexts/ThemeContext';
import { ToastProvider } from '../contexts/ToastContext';
import { TokenUsageProvider } from '../contexts/TokenUsageContext';
import { LOGIN_ROUTE, resetLoginRedirectLatch } from '../lib/auth-redirect';
import AppLayout from '../routes/(app)';
import Dashboard from '../routes/(app)/dashboard.csr';

/** The hosted deployment's own description of itself: authentication required. */
const HOSTED_CAPABILITIES = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  pdfExport: false,
};

/** RFC 7807 body the access point returns for an unauthenticated request. */
const UNAUTHORIZED_BODY = {
  type: 'https://agent-harbor.com/problems/unauthorized',
  title: 'Unauthorized',
  status: 401,
  detail: 'Authentication required',
};

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

/** Every URL the rendered tree requested, in order. */
let requestedUrls: string[] = [];

/**
 * A signed-out browser: every API read answers 401.
 *
 * `capabilitiesStatus` varies the one endpoint whose answer decides whether the
 * app even knows authentication is in play.
 */
function signedOutFetch(capabilitiesStatus: number): typeof fetch {
  return vi.fn(async (input: RequestInfo | URL) => {
    const url = typeof input === 'string' ? input : input.toString();
    requestedUrls.push(url);
    if (url.includes('/platform/capabilities')) {
      return capabilitiesStatus === 200
        ? jsonResponse(200, HOSTED_CAPABILITIES)
        : jsonResponse(capabilitiesStatus, UNAUTHORIZED_BODY);
    }
    return jsonResponse(401, UNAUTHORIZED_BODY);
  }) as unknown as typeof fetch;
}

/**
 * Whether the dashboard route itself ran.
 *
 * `/agents` is read only by the dashboard route, so its absence proves the route
 * never mounted — the point of a gate is that the surface behind it is not
 * constructed, not merely hidden.
 */
function dashboardRouteRan(): boolean {
  return requestedUrls.some(url => url.includes('/agents'));
}

const originalLocation = window.location;
let replaceSpy: ReturnType<typeof vi.fn>;

function stubLocation(pathname = '/'): void {
  replaceSpy = vi.fn();
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: {
      pathname,
      search: '',
      href: `http://localhost${pathname}`,
      origin: 'http://localhost',
      replace: replaceSpy,
      reload: vi.fn(),
    },
  });
}

/** The dashboard exactly as `app.tsx` and the `(app)` route group assemble it. */
function renderDashboardAtRoot() {
  return render(() => (
    <MetaProvider>
      <AppErrorBoundary>
        <PlatformProvider>
          <ThemeProvider>
            <ToastProvider>
              <SessionProvider>
                <DraftProvider>
                  <FocusProvider>
                    <BreadcrumbProvider>
                      <TokenUsageProvider>
                        <MemoryRouter root={props => <Suspense>{props.children}</Suspense>}>
                          <Route path="" component={AppLayout}>
                            <Route path="/" component={Dashboard} />
                          </Route>
                        </MemoryRouter>
                      </TokenUsageProvider>
                    </BreadcrumbProvider>
                  </FocusProvider>
                </DraftProvider>
              </SessionProvider>
            </ToastProvider>
          </ThemeProvider>
        </PlatformProvider>
      </AppErrorBoundary>
    </MetaProvider>
  ));
}

/** Whether any crash state is on screen (ours, or SolidStart's own wording). */
function crashStateOnScreen(): string | undefined {
  if (screen.queryByTestId('app-error-unknown')) {
    return 'app-error-unknown';
  }
  if (document.body.textContent?.includes('Uncaught Client Exception')) {
    return 'Uncaught Client Exception';
  }
  return undefined;
}

describe('unauthenticated first load', () => {
  beforeEach(() => {
    resetLoginRedirectLatch();
    stubLocation('/');
    requestedUrls = [];
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
    resetLoginRedirectLatch();
  });

  it('redirects to the sign-in route and renders no crash state', async () => {
    vi.stubGlobal('fetch', signedOutFetch(200));

    renderDashboardAtRoot();

    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith(LOGIN_ROUTE));
    expect(crashStateOnScreen()).toBeUndefined();
    // The viewer is offered a way in, not a dead end.
    expect(screen.getByRole('link', { name: 'Sign in' }).getAttribute('href')).toBe(LOGIN_ROUTE);
    // And no task feed: an unauthenticated viewer is never shown the dashboard.
    expect(screen.queryByTestId('task-feed')).toBeNull();
    expect(dashboardRouteRan()).toBe(false);
  });

  it('fails closed when the capabilities endpoint itself requires a session', async () => {
    // The endpoint that tells the app "this deployment authenticates" is itself
    // behind the session in some deployments. Treating its 401 as "no
    // authentication configured" opened the gate and mounted the dashboard for a
    // signed-out viewer — which is precisely how the 401 cascade reached the
    // error boundary in production.
    vi.stubGlobal('fetch', signedOutFetch(401));

    renderDashboardAtRoot();

    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith(LOGIN_ROUTE));
    expect(crashStateOnScreen()).toBeUndefined();
    expect(screen.queryByTestId('task-feed')).toBeNull();
    expect(dashboardRouteRan()).toBe(false);
  });

  it('never sends a local-mode viewer to sign-in, whatever answers 401', async () => {
    // Local mode (`ah webui`, and the Electron app that loads it) has no hosted
    // sign-in: `/auth/login` renders only the upgrade panel there. A 401 there
    // (single-user REST auth, a data endpoint without its UI credential) must
    // not replace the viewer's page with that dead end.
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input.toString();
        requestedUrls.push(url);
        if (url.includes('/platform/capabilities')) {
          return jsonResponse(200, { mode: 'local', auth: false });
        }
        return jsonResponse(401, UNAUTHORIZED_BODY);
      }) as unknown as typeof fetch,
    );

    renderDashboardAtRoot();

    // The dashboard mounts (no hosted gate in local mode) and its reads fail.
    await vi.waitFor(() => expect(dashboardRouteRan()).toBe(true));
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(replaceSpy).not.toHaveBeenCalled();
  });

  it('navigates once even though the whole first paint is unauthorized', async () => {
    vi.stubGlobal('fetch', signedOutFetch(200));

    renderDashboardAtRoot();

    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalled());
    // Give every parallel listing a chance to answer 401 before counting.
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(replaceSpy).toHaveBeenCalledTimes(1);
  });
});
