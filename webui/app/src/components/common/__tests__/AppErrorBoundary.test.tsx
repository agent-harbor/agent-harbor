/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the application error boundary.
 *
 * Each case throws from inside the boundary exactly as a rejected `createAsync`
 * read does, and asserts that the viewer is given the right way forward rather
 * than SolidStart's "Uncaught Client Exception" — while an unclassified failure
 * keeps reporting itself verbatim.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { AppErrorBoundary } from '../AppErrorBoundary';
import {
  LOGIN_ROUTE,
  resetLoginRedirectLatch,
  enableSingleUserLoginRedirect,
  setHostedLoginRedirectEnabled,
} from '~/lib/auth-redirect';

/** Throws during render, the way a rejected resource read does. */
function Boom(props: { error: unknown }): JSX.Element {
  throw props.error;
}

function unauthorizedError(): Error {
  return Object.assign(new Error('Unauthorized: Authentication required'), {
    name: 'ApiClientError',
    status: 401,
  });
}

const originalLocation = window.location;
let replaceSpy: ReturnType<typeof vi.fn>;
let reloadSpy: ReturnType<typeof vi.fn>;
let consoleErrorSpy: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  resetLoginRedirectLatch();
  // A hosted deployment, unless a case says otherwise: the only kind with a
  // sign-in page to redirect to.
  setHostedLoginRedirectEnabled(true);
  replaceSpy = vi.fn();
  reloadSpy = vi.fn();
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: { pathname: '/', search: '', replace: replaceSpy, reload: reloadSpy },
  });
  consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => undefined);
});

afterEach(() => {
  cleanup();
  consoleErrorSpy.mockRestore();
  Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
  resetLoginRedirectLatch();
});

describe('AppErrorBoundary', () => {
  it('turns an unauthenticated failure into a sign-in redirect', () => {
    render(() => (
      <AppErrorBoundary>
        <Boom error={unauthorizedError()} />
      </AppErrorBoundary>
    ));

    expect(screen.getByTestId('app-error-unauthenticated')).toBeTruthy();
    expect(replaceSpy).toHaveBeenCalledWith(LOGIN_ROUTE);
    expect(screen.queryByTestId('app-error-unknown')).toBeNull();
    // The interim state still offers a manual way in, because navigation can be
    // blocked (an embedded webview, a stubbed location).
    expect(screen.getByRole('link', { name: 'Sign in' }).getAttribute('href')).toBe(LOGIN_ROUTE);
  });

  it("sends a 401 to the hub's own sign-in page on a hub that requires sign-in (WSIGN-AREQ1)", async () => {
    resetLoginRedirectLatch();
    // On a hub a 401 navigates once the session check finds it signed out
    // (`handleUnauthorized`); this case's session is gone.
    enableSingleUserLoginRedirect('/auth/password', async () => ({ kind: 'signed-out' }));
    render(() => (
      <AppErrorBoundary>
        <Boom error={unauthorizedError()} />
      </AppErrorBoundary>
    ));

    expect(screen.getByTestId('app-error-unauthenticated')).toBeTruthy();
    expect(screen.queryByTestId('app-error-unknown')).toBeNull();
    expect(screen.queryByText('Something went wrong')).toBeNull();
    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith('/auth/password'));
    expect(screen.getByRole('link', { name: 'Sign in' }).getAttribute('href')).toBe(
      '/auth/password',
    );
  });

  it('says the hub refused the request, not "not signed in", when the session is live', async () => {
    // A hub over plain HTTP can refuse one request with 401 while the session
    // is live; the panel must not tell a signed-in operator to sign in.
    resetLoginRedirectLatch();
    enableSingleUserLoginRedirect('/auth/password', async () => ({
      kind: 'signed-in',
      session: { method: 'password', keepSignedIn: false, expiresAt: 0 },
    }));
    render(() => (
      <AppErrorBoundary>
        <Boom error={unauthorizedError()} />
      </AppErrorBoundary>
    ));

    await vi.waitFor(() => expect(screen.getByTestId('app-error-refused')).toBeTruthy());
    expect(screen.queryByTestId('app-error-unauthenticated')).toBeNull();
    expect(screen.queryByText(/not signed in/i)).toBeNull();
    expect(replaceSpy).not.toHaveBeenCalled();
  });

  it('reports a 401 as a failure, without redirecting, when there is no hosted sign-in', () => {
    // Local mode and the Electron app have no sign-in page to go to.
    resetLoginRedirectLatch();
    setHostedLoginRedirectEnabled(false);

    render(() => (
      <AppErrorBoundary>
        <Boom error={unauthorizedError()} />
      </AppErrorBoundary>
    ));

    expect(replaceSpy).not.toHaveBeenCalled();
    expect(screen.queryByTestId('app-error-unauthenticated')).toBeNull();
    expect(screen.getByTestId('app-error-message').textContent).toContain(
      'Unauthorized: Authentication required',
    );
  });

  it('offers a reload when the loaded shell references assets that no longer exist', () => {
    render(() => (
      <AppErrorBoundary>
        <Boom
          error={
            new TypeError(
              'Failed to load module script: Expected a JavaScript-or-Wasm module script but the ' +
                'server responded with a MIME type of "text/html".',
            )
          }
        />
      </AppErrorBoundary>
    ));

    expect(screen.getByTestId('app-error-stale-assets')).toBeTruthy();
    expect(replaceSpy).not.toHaveBeenCalled();

    screen.getByRole('button', { name: 'Reload' }).click();
    expect(reloadSpy).toHaveBeenCalledTimes(1);
  });

  it('reports a genuine failure verbatim instead of redirecting', () => {
    const error = Object.assign(new Error('Internal Server Error: database is unreachable'), {
      name: 'ApiClientError',
      status: 500,
    });

    render(() => (
      <AppErrorBoundary>
        <Boom error={error} />
      </AppErrorBoundary>
    ));

    expect(screen.getByTestId('app-error-unknown')).toBeTruthy();
    expect(screen.getByTestId('app-error-message').textContent).toBe(
      'Internal Server Error: database is unreachable',
    );
    expect(replaceSpy).not.toHaveBeenCalled();
    // Still logged, so an authenticated user's real failure remains diagnosable.
    expect(consoleErrorSpy).toHaveBeenCalledWith(
      '[AppErrorBoundary] unhandled application error:',
      error,
    );
  });

  it('renders children untouched when nothing throws', () => {
    render(() => (
      <AppErrorBoundary>
        <div data-testid="app-body">dashboard</div>
      </AppErrorBoundary>
    ));

    expect(screen.getByTestId('app-body')).toBeTruthy();
    expect(screen.queryByTestId('app-error-unauthenticated')).toBeNull();
    expect(consoleErrorSpy).not.toHaveBeenCalled();
  });
});
