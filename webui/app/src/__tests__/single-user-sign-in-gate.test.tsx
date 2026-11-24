/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WSIGN-AREQ1 (specs/WebUI-PRD.md): on a single-user hub that requires sign-in,
 * any page visited signed out leads to the hub's sign-in page and keeps the
 * page asked for (path, query and fragment) as `next`. The operator reported
 * the opposite on 2026-11-05: the hub's home page showed "Something went wrong"
 * (the error boundary), because local mode never redirected a 401.
 *
 * These cases assemble the real provider stack of `app.tsx`, the real `(app)`
 * layout with its gate and the real dashboard route, exactly as
 * `unauthenticated-first-load.test.tsx` does for the hosted platform, and vary
 * only the ambient `fetch`.
 *
 * Mock justification: `fetch` is a stub that answers as a hub would, because
 * these component tests run without a hub. The hub's own answers (`required`,
 * the session route) are covered against a real server in
 * `crates/ah-rest-server/tests/webui_sessions.rs`, and the whole flow in a
 * browser against a real hub by
 * `webui/e2e-tests/sign-in/test_hub_signed_out_page_goes_to_sign_in_and_back.spec.ts`.
 * `window.location` is replaced because jsdom cannot navigate.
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
import { resetLoginRedirectLatch } from '../lib/auth-redirect';
import AppLayout from '../routes/(app)';
import Dashboard from '../routes/(app)/dashboard.csr';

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

let requestedUrls: string[] = [];

interface HubAnswers {
  /** The `required` field of `GET /api/v1/auth/webui/sign-in`; absent from an older hub. */
  required?: boolean | undefined;
  /** The sign-in mode the hub reports. */
  mode?: 'password' | 'passkey' | 'password+passkey';
  /** The status of `GET /api/v1/auth/webui/session`. */
  sessionStatus: number;
}

/**
 * A hub in local (single-user) mode. Every other API read answers 200 when the
 * browser holds a session and 401 when it does not, as the hub's tenant
 * middleware does.
 */
function hubFetch(answers: HubAnswers): typeof fetch {
  const signedIn = answers.sessionStatus === 200;
  return vi.fn(async (input: RequestInfo | URL) => {
    const url = typeof input === 'string' ? input : input.toString();
    requestedUrls.push(url);
    if (url.includes('/platform/capabilities')) {
      return jsonResponse(200, { mode: 'local', auth: false });
    }
    if (url.includes('/auth/webui/sign-in')) {
      const mode = answers.mode ?? 'password';
      const body: Record<string, unknown> = {
        mode,
        password: mode !== 'passkey',
        passkey: mode !== 'password',
        enrol: false,
      };
      if (answers.required !== undefined) {
        body['required'] = answers.required;
      }
      return jsonResponse(200, body);
    }
    if (url.includes('/auth/webui/session')) {
      return signedIn
        ? jsonResponse(200, { method: 'password', keepSignedIn: false, expiresAt: 2_000_000_000 })
        : jsonResponse(401, UNAUTHORIZED_BODY);
    }
    if (!signedIn) {
      return jsonResponse(401, UNAUTHORIZED_BODY);
    }
    return jsonResponse(200, { items: [], data: [] });
  }) as unknown as typeof fetch;
}

/** Whether the dashboard route itself ran (only it reads `/agents`). */
function dashboardRouteRan(): boolean {
  return requestedUrls.some(url => url.includes('/agents'));
}

const originalLocation = window.location;
let replaceSpy: ReturnType<typeof vi.fn>;

function stubLocation(pathname: string, search = '', hash = ''): void {
  replaceSpy = vi.fn();
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: {
      pathname,
      search,
      hash,
      href: `http://hub.example:39030${pathname}${search}${hash}`,
      origin: 'http://hub.example:39030',
      replace: replaceSpy,
      reload: vi.fn(),
    },
  });
}

function renderDashboard() {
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

describe('single-user sign-in gate (WSIGN-AREQ1)', () => {
  beforeEach(() => {
    resetLoginRedirectLatch();
    requestedUrls = [];
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
    resetLoginRedirectLatch();
  });

  it('single-user hub redirects a signed-out first load with next', async () => {
    stubLocation('/tasks/abc', '?at=1', '#moment-3');
    vi.stubGlobal('fetch', hubFetch({ required: true, sessionStatus: 401 }));

    renderDashboard();

    await vi.waitFor(() =>
      expect(replaceSpy).toHaveBeenCalledWith(
        `/auth/password?next=${encodeURIComponent('/tasks/abc?at=1#moment-3')}`,
      ),
    );
    // The page asked for was never constructed, and no crash state was shown.
    expect(dashboardRouteRan()).toBe(false);
    expect(screen.queryByTestId('app-error-unknown')).toBeNull();
    expect(replaceSpy).toHaveBeenCalledTimes(1);
  });

  it('sends a passkey-only hub to the passkey page', async () => {
    stubLocation('/');
    vi.stubGlobal('fetch', hubFetch({ required: true, mode: 'passkey', sessionStatus: 401 }));

    renderDashboard();

    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith('/auth/passkey'));
    expect(dashboardRouteRan()).toBe(false);
  });

  it('renders the page for a signed-in browser and never redirects', async () => {
    stubLocation('/');
    vi.stubGlobal('fetch', hubFetch({ required: true, sessionStatus: 200 }));

    renderDashboard();

    await vi.waitFor(() => expect(dashboardRouteRan()).toBe(true));
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(replaceSpy).not.toHaveBeenCalled();
  });

  it('keeps today’s behaviour on a server that does not require sign-in', async () => {
    // A workstation daemon reached through its one-time link: `required` is
    // false (or absent, from an older hub), so a 401 never navigates.
    for (const required of [false, undefined]) {
      cleanup();
      resetLoginRedirectLatch();
      requestedUrls = [];
      stubLocation('/');
      vi.stubGlobal('fetch', hubFetch({ required, sessionStatus: 401 }));

      renderDashboard();

      await vi.waitFor(() => expect(dashboardRouteRan()).toBe(true));
      await new Promise(resolve => setTimeout(resolve, 50));
      expect(replaceSpy).not.toHaveBeenCalled();
    }
  });
});
