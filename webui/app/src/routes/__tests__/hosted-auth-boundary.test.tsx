/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import type { Component, JSX } from 'solid-js';

import { PlatformProvider, type PlatformCapabilities } from '~/contexts/PlatformContext';
import AppLayout from '../(app)';
import AdminLayout from '../admin';
import PortalLayout from '../portal';

const routerState = vi.hoisted(() => ({
  pathname: '/admin',
}));

vi.mock('@solidjs/router', () => ({
  A: (props: { href: string; children: JSX.Element }) => <a href={props.href}>{props.children}</a>,
  useLocation: () => ({
    get pathname() {
      return routerState.pathname;
    },
  }),
  useNavigate: () => () => {},
}));

vi.mock('@solidjs/meta', () => ({
  Meta: () => null,
  Title: (props: { children: JSX.Element }) => <>{props.children}</>,
}));

vi.mock('../../components/layout/Navbar', () => ({
  Navbar: () => <nav data-testid="app-navbar">App navigation</nav>,
}));

vi.mock('../../components/layout/Footer', () => ({
  Footer: () => <footer data-testid="app-footer">App footer</footer>,
}));

const HOSTED_CAPABILITIES: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  pdfExport: true,
};

const LOCAL_CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

type MockUserResponse = { status: number; body?: unknown } | { reject: Error };

function mockPlatformFetch(capabilities: PlatformCapabilities, userResponse?: MockUserResponse) {
  const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
    const url = input.toString();

    if (url === '/api/v1/platform/capabilities') {
      return new Response(JSON.stringify(capabilities), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }

    if (url === '/api/v1/user/me') {
      if (!userResponse) {
        throw new Error('Unexpected user endpoint request');
      }
      if ('reject' in userResponse) {
        throw userResponse.reject;
      }
      return new Response(JSON.stringify(userResponse.body ?? {}), {
        status: userResponse.status,
        headers: { 'Content-Type': 'application/json' },
      });
    }

    throw new Error(`Unexpected fetch to ${url}`);
  });

  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

function renderAdmin(pathname = '/admin') {
  routerState.pathname = pathname;
  const Admin = AdminLayout as unknown as Component<{ children: JSX.Element }>;

  return render(() => (
    <PlatformProvider>
      <Admin>
        <div data-testid="admin-content">Sensitive admin content</div>
      </Admin>
    </PlatformProvider>
  ));
}

function renderApp() {
  routerState.pathname = '/dashboard';
  const App = AppLayout as unknown as Component<{ children: JSX.Element }>;

  return render(() => (
    <PlatformProvider>
      <App>
        <div data-testid="app-content">Protected dashboard content</div>
      </App>
    </PlatformProvider>
  ));
}

function renderPortal() {
  routerState.pathname = '/portal';
  const Portal = PortalLayout as unknown as Component<{ children: JSX.Element }>;

  return render(() => (
    <PlatformProvider>
      <Portal>
        <div data-testid="portal-content">Sensitive tenant portal content</div>
      </Portal>
    </PlatformProvider>
  ));
}

describe('hosted auth route boundary', () => {
  beforeEach(() => {
    routerState.pathname = '/admin';
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  it('blocks the hosted dashboard shell when the current-user contract is unavailable', async () => {
    const fetchMock = mockPlatformFetch(HOSTED_CAPABILITIES, { status: 404 });

    renderApp();

    expect(await screen.findByText('Authentication required')).toBeTruthy();
    expect(screen.queryByTestId('app-content')).toBeNull();
    expect(screen.queryByTestId('app-navbar')).toBeNull();
    expect(screen.queryByTestId('app-footer')).toBeNull();
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/user/me',
      expect.objectContaining({ credentials: 'same-origin' }),
    );
  });

  it('allows the local dashboard shell without fetching a user session', async () => {
    const fetchMock = mockPlatformFetch(LOCAL_CAPABILITIES);

    renderApp();

    expect(await screen.findByTestId('app-content')).toBeTruthy();
    expect(screen.getByTestId('app-navbar')).toBeTruthy();
    expect(screen.getByTestId('app-footer')).toBeTruthy();
    // The capabilities, whether the server requires sign-in (WSIGN-AREQ1), the
    // header's inbox (Inbox Prioritization M5), and the left sidebar's tree,
    // open on every page (WUI-SH-10: conversations, initiatives, sessions,
    // history, the fleet pulse, whose "N/M executors" reads the executor
    // summary that a local server serves too); never the user session.
    await waitFor(() => expect(fetchMock).toHaveBeenCalled());
    const urls = fetchMock.mock.calls.map(call => String(call[0]));
    expect(urls.filter(url => url.includes('/api/v1/user/me'))).toEqual([]);
    const allowed =
      /\/api\/v1\/(platform|inbox|auth\/webui\/sign-in|manager\/conversations|initiatives|sessions|chat-history|metrics\/tokens|fleet|executors\/summary(\?|$))/;
    expect(urls.filter(url => !allowed.test(url))).toEqual([]);
  });

  it('blocks hosted unauthenticated sessions from rendering admin content or navigation', async () => {
    const fetchMock = mockPlatformFetch(HOSTED_CAPABILITIES, { status: 401 });

    renderAdmin();

    expect(await screen.findByText('Authentication required')).toBeTruthy();
    expect(screen.queryByTestId('admin-content')).toBeNull();
    expect(screen.queryByText('Tenants')).toBeNull();
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/user/me',
      expect.objectContaining({ credentials: 'same-origin' }),
    );
  });

  it('blocks hosted non-admin users from rendering admin content or navigation', async () => {
    mockPlatformFetch(HOSTED_CAPABILITIES, {
      status: 200,
      body: {
        id: 'user-portal',
        email: 'portal@example.com',
        role: 'member',
        roles: ['viewer'],
      },
    });

    renderAdmin('/admin/tenants');

    expect(await screen.findByText('Administrator access required')).toBeTruthy();
    expect(screen.queryByTestId('admin-content')).toBeNull();
    expect(screen.queryByText('Tenants')).toBeNull();
  });

  it('allows hosted platform admins to render admin content', async () => {
    mockPlatformFetch(HOSTED_CAPABILITIES, {
      status: 200,
      body: {
        id: 'user-admin',
        email: 'admin@example.com',
        roles: ['platform_admin'],
      },
    });

    renderAdmin();

    expect(await screen.findByTestId('admin-content')).toBeTruthy();
    expect(screen.getByText('Tenants')).toBeTruthy();
    expect(screen.queryByText('Administrator access required')).toBeNull();
  });

  // Self-Hosted-Fleet M14: the admin plane is hosted-only. An open-source
  // (local) deployment shows the not-available page, without fetching a user
  // session and without rendering admin content or navigation.
  it('shows local mode admin routes as not available without fetching a user session', async () => {
    const fetchMock = mockPlatformFetch(LOCAL_CAPABILITIES);

    renderAdmin();

    expect(await screen.findByTestId('hosted-route-unavailable')).toBeTruthy();
    expect(screen.queryByTestId('admin-content')).toBeNull();
    expect(screen.queryByText('Tenants')).toBeNull();
    // Local mode asks the server whether it requires sign-in (WSIGN-AREQ1), and
    // never for a hosted user session.
    await waitFor(() =>
      expect(fetchMock.mock.calls.map(call => String(call[0]))).toEqual([
        '/api/v1/platform/capabilities',
        '/api/v1/auth/webui/sign-in',
      ]),
    );
  });

  it('blocks hosted unauthenticated sessions from rendering portal content', async () => {
    mockPlatformFetch(HOSTED_CAPABILITIES, { status: 403 });

    renderPortal();

    expect(await screen.findByText('Authentication required')).toBeTruthy();
    expect(screen.queryByTestId('portal-content')).toBeNull();
  });
});
