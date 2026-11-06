/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/auth/sign-out` (`specs/WebUI-PRD.md`, WSIGN-AREQ3): the page signs out only
 * on the user's click. Opening it, which any site can make a browser do, sends
 * no request at all. After the hub ends the session the browser goes to the
 * current sign-in page (the login route the app resolved), not a fixed one,
 * and when the hub cannot be reached the page says so and stays.
 *
 * Mock justification: `fetch` is a stub that records requests and answers as
 * the hub does, because this component test runs without a hub; the hub's
 * sign-out (revocation, the cleared cookie) is covered against a real server in
 * `crates/ah-rest-server/tests/webui_sessions.rs`. `window.location` is
 * replaced because jsdom cannot navigate.
 */

import { MemoryRouter, Route } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { enableSingleUserLoginRedirect, resetLoginRedirectLatch } from '~/lib/auth-redirect';
import SignOutRoute from '../sign-out';

let requests: { url: string; method: string }[] = [];

function stubHub(signOutStatus: number | 'unreachable', mode = 'password') {
  requests = [];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      requests.push({ url, method: init?.method ?? 'GET' });
      if (url === '/api/v1/auth/webui/sign-out') {
        if (signOutStatus === 'unreachable') {
          throw new TypeError('Failed to fetch');
        }
        return new Response(null, { status: signOutStatus });
      }
      if (url === '/api/v1/auth/webui/sign-in') {
        return new Response(
          JSON.stringify({ mode, password: mode !== 'passkey', passkey: mode !== 'password' }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      }
      return new Response(null, { status: 404 });
    }),
  );
}

const originalLocation = window.location;
let replaceSpy: ReturnType<typeof vi.fn>;

beforeEach(() => {
  resetLoginRedirectLatch();
  replaceSpy = vi.fn();
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: { pathname: '/auth/sign-out', search: '', hash: '', replace: replaceSpy },
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
  resetLoginRedirectLatch();
});

function renderPage() {
  return render(() => (
    <MetaProvider>
      <MemoryRouter>
        <Route path="*" component={SignOutRoute} />
      </MemoryRouter>
    </MetaProvider>
  ));
}

describe('/auth/sign-out (WSIGN-AREQ3)', () => {
  it('sends no request until the button is clicked', async () => {
    stubHub(204);
    renderPage();

    const button = await screen.findByRole('button', { name: 'Sign out' });
    // Let any on-load effect run: none may reach the hub.
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(requests).toEqual([]);
    expect(replaceSpy).not.toHaveBeenCalled();

    await fireEvent.click(button);
    await vi.waitFor(() =>
      expect(requests).toContainEqual({ url: '/api/v1/auth/webui/sign-out', method: 'POST' }),
    );
  });

  it('goes to the current login route after signing out', async () => {
    // The app resolved the hub's sign-in page at start: a passkey hub.
    enableSingleUserLoginRedirect('/auth/passkey');
    stubHub(204);
    renderPage();

    await fireEvent.click(await screen.findByRole('button', { name: 'Sign out' }));
    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith('/auth/passkey'));
  });

  it('asks the hub for its sign-in page when the login route is not settled yet', async () => {
    stubHub(204, 'passkey');
    renderPage();

    await fireEvent.click(await screen.findByRole('button', { name: 'Sign out' }));
    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith('/auth/passkey'));

    cleanup();
    replaceSpy.mockReset();
    stubHub(204, 'password');
    renderPage();
    await fireEvent.click(await screen.findByRole('button', { name: 'Sign out' }));
    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith('/auth/password'));
  });

  it('stays and says so when the hub cannot be reached', async () => {
    stubHub('unreachable');
    renderPage();

    await fireEvent.click(await screen.findByRole('button', { name: 'Sign out' }));
    expect(await screen.findByText(/this browser is still signed in/)).toBeTruthy();
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Sign out' }).hasAttribute('disabled')).toBe(false);
  });
});
