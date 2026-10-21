/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * End-to-end coverage of the BROWSER sign-in path, through the real form and the
 * real API client.
 *
 * This closes a real hole in the test pyramid. `auth-pages.test.tsx` drives the
 * same form but with the API client replaced by a spy, and the deployment smoke
 * checks mint a session over the JSON API and inject the cookies straight into a
 * headless browser — so nothing exercised what a human actually does: type into
 * the form and let the app's own client carry the request. Everything between
 * the submit handler and `fetch` (the endpoint, the `clientType: "browser"`
 * cookie-session contract, `credentials: 'include'`, the CSRF mirror header, the
 * absence of any bearer token in browser JS) was untested.
 *
 * Only the network is faked; its shape mirrors `webui/mock-server`'s
 * `POST /api/v1/auth/signin`.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { resetLoginRedirectLatch, setHostedLoginRedirectEnabled } from '~/lib/auth-redirect';

const harness = vi.hoisted(() => ({
  navigateSpy: vi.fn(),
  searchParamsStore: { current: {} as Record<string, string> },
}));

vi.mock('@solidjs/router', () => ({
  A: (props: { children?: JSX.Element; href?: string }) => (
    <a href={props.href}>{props.children}</a>
  ),
  useNavigate: () => harness.navigateSpy,
  useSearchParams: () => [harness.searchParamsStore.current],
}));

vi.mock('@solidjs/meta', () => ({
  Title: (props: { children?: JSX.Element }) => <title>{props.children}</title>,
}));

// Sign-in is a platform feature: the route shell renders the real form only when
// the `auth` capability is on. (The local/OSS degradation is covered by
// `routes/__tests__/local-mode-shell.test.tsx`.)
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    capabilities: () => ({
      mode: 'hosted' as const,
      auth: true,
      billing: true,
      teams: true,
      managedExecutors: true,
      pdfExport: false,
    }),
    loading: () => false,
    user: () => null,
    authStatus: () => 'unauthenticated' as const,
    sessionLoading: () => false,
    authRequired: () => true,
    authenticated: () => false,
    isPlatformAdmin: () => false,
  }),
}));

// NOTE: `~/lib/api` is deliberately NOT mocked. The point of this file is the
// real client's transport.
import LoginRoute from '../login';

const SIGNED_IN_USER = {
  user: { id: 'user-1', email: 'user@example.com', name: 'Example User' },
};

interface RecordedRequest {
  url: string;
  init: RequestInit;
}

let requests: RecordedRequest[] = [];
let replaceSpy: ReturnType<typeof vi.fn>;
const originalLocation = window.location;

/** Installs a `fetch` that records requests and answers the sign-in endpoint. */
function stubSignInFetch(status: number, body: unknown): void {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init: RequestInit = {}) => {
      requests.push({ url: typeof input === 'string' ? input : input.toString(), init });
      return new Response(JSON.stringify(body), {
        status,
        headers: { 'content-type': 'application/json' },
      });
    }),
  );
}

function signInRequest(): RecordedRequest {
  const request = requests.find(candidate => candidate.url.endsWith('/api/v1/auth/signin'));
  if (!request) {
    throw new Error(`no sign-in request was issued; saw: ${requests.map(r => r.url).join(', ')}`);
  }
  return request;
}

function headerValue(init: RequestInit, name: string): string | undefined {
  const headers = (init.headers ?? {}) as Record<string, string>;
  const match = Object.keys(headers).find(key => key.toLowerCase() === name.toLowerCase());
  return match ? headers[match] : undefined;
}

async function submitCredentials(email: string, password: string): Promise<void> {
  await fireEvent.input(screen.getByLabelText('Email'), { target: { value: email } });
  await fireEvent.input(screen.getByLabelText('Password'), { target: { value: password } });
  await fireEvent.click(screen.getByRole('button', { name: 'Sign In' }));
}

beforeEach(() => {
  requests = [];
  harness.navigateSpy.mockReset();
  harness.searchParamsStore.current = {};
  resetLoginRedirectLatch();
  // The mocked platform is hosted; the real provider would report that.
  setHostedLoginRedirectEnabled(true);
  replaceSpy = vi.fn();
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: { pathname: '/auth/login', search: '', replace: replaceSpy, reload: vi.fn() },
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
  resetLoginRedirectLatch();
});

describe('browser sign-in through the real form and API client', () => {
  it('posts the cookie-session sign-in the server expects', async () => {
    stubSignInFetch(200, SIGNED_IN_USER);
    render(() => <LoginRoute />);

    await submitCredentials('user@example.com', 'Secret1x');

    const request = signInRequest();
    expect(request.init.method).toBe('POST');
    // The browser model: the server sets the session cookie, so credentials must
    // travel and no bearer token may ever reach browser JS.
    expect(request.init.credentials).toBe('include');
    expect(JSON.parse(String(request.init.body))).toEqual({
      email: 'user@example.com',
      password: 'Secret1x',
      clientType: 'browser',
    });
    expect(headerValue(request.init, 'authorization')).toBeUndefined();
    expect(headerValue(request.init, 'content-type')).toBe('application/json');
  });

  it('lands the viewer on the dashboard after a successful sign-in', async () => {
    stubSignInFetch(200, SIGNED_IN_USER);
    render(() => <LoginRoute />);

    await submitCredentials('user@example.com', 'Secret1x');

    await vi.waitFor(() =>
      expect(harness.navigateSpy).toHaveBeenCalledWith('/', { replace: true }),
    );
  });

  it('returns the viewer to the page that sent them to sign in', async () => {
    // This is the other half of the unauthenticated redirect: the transport
    // records where the viewer was denied in `next`, and sign-in honours it.
    harness.searchParamsStore.current = { next: '/tasks/abc' };
    stubSignInFetch(200, SIGNED_IN_USER);
    render(() => <LoginRoute />);

    await submitCredentials('user@example.com', 'Secret1x');

    await vi.waitFor(() =>
      expect(harness.navigateSpy).toHaveBeenCalledWith('/tasks/abc', { replace: true }),
    );
  });

  it('ignores a next parameter that names another origin', async () => {
    harness.searchParamsStore.current = { next: '//evil.example/phish' };
    stubSignInFetch(200, SIGNED_IN_USER);
    render(() => <LoginRoute />);

    await submitCredentials('user@example.com', 'Secret1x');

    await vi.waitFor(() =>
      expect(harness.navigateSpy).toHaveBeenCalledWith('/', { replace: true }),
    );
  });

  it('shows the rejection inline and does not bounce the viewer off the form', async () => {
    // A wrong password is an HTTP 401 like any other. The central redirect must
    // not fire here: reloading the login page would discard this message.
    stubSignInFetch(401, {
      type: 'https://agent-harbor.com/problems/unauthorized',
      title: 'Unauthorized',
      status: 401,
      detail: 'Invalid email or password',
    });
    render(() => <LoginRoute />);

    await submitCredentials('user@example.com', 'WrongPass1');

    expect(await screen.findByText(/Invalid email or password/)).toBeTruthy();
    expect(harness.navigateSpy).not.toHaveBeenCalled();
    expect(replaceSpy).not.toHaveBeenCalled();
  });

  it('validates before touching the network', async () => {
    stubSignInFetch(200, SIGNED_IN_USER);
    render(() => <LoginRoute />);

    await fireEvent.click(screen.getByRole('button', { name: 'Sign In' }));

    expect(screen.getByText('Email is required')).toBeTruthy();
    expect(screen.getByText('Password is required')).toBeTruthy();
    expect(requests).toHaveLength(0);
  });

  it('echoes the readable CSRF mirror cookie on the sign-in mutation', async () => {
    // jsdom will not store a `__Host-` prefixed cookie over http://localhost, so
    // the mirror cookie is presented through a getter instead.
    const cookieDescriptor = Object.getOwnPropertyDescriptor(Document.prototype, 'cookie');
    Object.defineProperty(document, 'cookie', {
      configurable: true,
      get: () => '__Host-ah_csrf=csrf%2Ftoken; other=x',
    });
    stubSignInFetch(200, SIGNED_IN_USER);

    try {
      render(() => <LoginRoute />);
      await submitCredentials('user@example.com', 'Secret1x');
    } finally {
      Reflect.deleteProperty(document, 'cookie');
      if (cookieDescriptor) {
        Object.defineProperty(Document.prototype, 'cookie', cookieDescriptor);
      }
    }

    expect(headerValue(signInRequest().init, 'X-CSRF-Token')).toBe('csrf/token');
  });
});
