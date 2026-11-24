/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0c verification — platform shell behaves correctly in local (OSS) mode.
 *
 * These cover the milestone E2E tests:
 *   - `e2e_local_mode_nav_core_only`  — the portal's section tabs show ONLY the core
 *     pages an open-source server serves (Credentials / Account limits /
 *     Documentation; the hosted-only ones are hidden, Self-Hosted-Fleet M14) and none
 *     of the capability-gated platform sections (Team / Subscription / Billing /
 *     Executors) when every capability is false.
 *   - `e2e_local_mode_upgrade_cta`    — hitting a platform route (/portal/team)
 *     in local mode renders the UpgradeCTA instead of crashing or 404ing.
 *   - `e2e_local_mode_auth_cta`       — hitting an auth route (/auth/login) in
 *     local mode renders the UpgradeCTA instead of the (platform-only) sign-in
 *     form.
 *
 * "Local mode" is the real, server-authored state: GET
 * /api/v1/platform/capabilities returns every feature false. The PlatformContext
 * is driven from that endpoint, so these tests stub `fetch` to return the
 * local-mode payload and assert the genuine shell degradation — not a test-only
 * shortcut.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor, within } from '@solidjs/testing-library';
import type { Component, JSX } from 'solid-js';

import { PlatformProvider, type PlatformCapabilities } from '~/contexts/PlatformContext';
import PortalLayout from '../portal';
import TeamRoute from '../portal/team';
import LoginRoute from '../auth/login';

// -----------------------------------------------------------------------------
// Test doubles for the SolidStart router / meta primitives the route shells use.
// -----------------------------------------------------------------------------

const routerState = vi.hoisted(() => ({ pathname: '/portal' }));

vi.mock('@solidjs/router', () => ({
  // The link with its attributes (the section tabs' `class` and `aria-current`).
  A: (props: JSX.AnchorHTMLAttributes<HTMLAnchorElement>) => <a {...props} />,
  useLocation: () => ({
    get pathname() {
      return routerState.pathname;
    },
  }),
  useNavigate: () => vi.fn(),
  useSearchParams: () => [{}],
  useParams: () => ({}),
}));

// The app frame's top bar and status bar have their own suites
// (components/layout/__tests__); here they are stand-ins, so the portal's own
// navigation is what is asserted.
vi.mock('../../components/layout/Navbar', () => ({
  Navbar: (props: { title?: string }) => (
    <nav data-testid="app-navbar">
      <h1>{props.title}</h1>
    </nav>
  ),
}));

vi.mock('../../components/layout/Footer', () => ({
  Footer: () => <footer data-testid="app-footer">App footer</footer>,
}));

vi.mock('@solidjs/meta', () => ({
  Meta: () => null,
  Title: (props: { children: JSX.Element }) => <>{props.children}</>,
}));

// Local mode — the OSS/default deployment: every platform capability disabled.
const LOCAL_CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

/**
 * Stubs `fetch` so the PlatformContext resolves to local-mode capabilities. No
 * /api/v1/user/me request is expected in local mode (auth is disabled), so any
 * such call is a test failure.
 */
function mockLocalModeFetch() {
  const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
    const url = input.toString();
    if (url === '/api/v1/platform/capabilities') {
      return new Response(JSON.stringify(LOCAL_CAPABILITIES), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    throw new Error(`Unexpected fetch to ${url}`);
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

function renderPortal() {
  routerState.pathname = '/portal/credentials';
  const Portal = PortalLayout as unknown as Component<{ children: JSX.Element }>;
  return render(() => (
    <PlatformProvider>
      <Portal>
        <div data-testid="portal-content">Dashboard content</div>
      </Portal>
    </PlatformProvider>
  ));
}

describe('M0c platform shell — local mode', () => {
  beforeEach(() => {
    routerState.pathname = '/portal';
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  // ===========================================================================
  // e2e_local_mode_nav_core_only
  // ===========================================================================
  describe('e2e_local_mode_nav_core_only', () => {
    it('shows only core sidebar sections and hides every platform nav item', async () => {
      mockLocalModeFetch();
      renderPortal();

      // The portal layout renders behind HostedAuthGate; in local mode auth is
      // not required so the content (and therefore the nav) renders immediately.
      await screen.findByTestId('portal-content');

      // The portal renders in the app frame (top bar, status bar), its
      // sections as the tab row under the "Portal" label, the current one
      // the top bar's title (specs/Design-System/WebUI/portal-and-admin.md).
      expect(screen.getByTestId('app-frame')).toBeTruthy();
      expect(screen.getByTestId('app-footer')).toBeTruthy();
      expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Credentials');
      const nav = within(screen.getByRole('navigation', { name: 'Portal sections' }));

      // The core pages an open-source server serves are present; the
      // current one is marked.
      const credentials = nav.getByText('Credentials');
      expect(credentials.getAttribute('aria-current')).toBe('page');
      expect(credentials.classList.contains('tab')).toBe(true);
      expect(nav.getByText('Account limits').getAttribute('aria-current')).toBeNull();
      expect(nav.getByText('Documentation')).toBeTruthy();

      // The hosted-only core pages (Self-Hosted-Fleet M14: `hostedOnly` in
      // lib/nav-registry.ts) are hidden on an open-source server.
      expect(screen.queryByText('Dashboard')).toBeNull();
      expect(screen.queryByText('API Keys')).toBeNull();
      expect(screen.queryByText('Usage')).toBeNull();
      expect(screen.queryByText('Support')).toBeNull();

      // Platform (capability-gated) nav items must be hidden in local mode.
      expect(screen.queryByText('Members')).toBeNull();
      expect(screen.queryByText('Invoices')).toBeNull();
      expect(screen.queryByText('Subscription')).toBeNull();
      expect(screen.queryByText('Executors')).toBeNull();
      // The capability-gated section dividers must be absent too.
      expect(screen.queryByText('Organization')).toBeNull();
    });
  });

  // ===========================================================================
  // e2e_local_mode_upgrade_cta
  // ===========================================================================
  describe('e2e_local_mode_upgrade_cta', () => {
    it('renders the UpgradeCTA (not a crash/404) for /portal/team in local mode', async () => {
      mockLocalModeFetch();
      routerState.pathname = '/portal/team';

      render(() => (
        <PlatformProvider>
          <TeamRoute />
        </PlatformProvider>
      ));

      // The PlatformOnly guard falls back to the UpgradeCTA because `teams` is
      // false. We wait because capabilities load asynchronously from the
      // (mocked) endpoint; the all-false default already yields the CTA, but the
      // assertion is robust to either ordering.
      expect(await screen.findByText('This feature requires Agent Harbor Platform')).toBeTruthy();
      // The platform feature implementation (the team table with its
      // Members/Invitations tabs) must NOT render — only the CTA. Note the CTA
      // copy itself contains the "Team Management" feature label, so we assert
      // against the table's tab controls instead.
      expect(screen.queryByRole('button', { name: 'Members' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Invitations' })).toBeNull();
    });
  });

  // ===========================================================================
  // e2e_local_mode_auth_cta
  // ===========================================================================
  describe('e2e_local_mode_auth_cta', () => {
    it('renders the UpgradeCTA (not the sign-in form) for /auth/login in local mode', async () => {
      mockLocalModeFetch();
      routerState.pathname = '/auth/login';

      render(() => (
        <PlatformProvider>
          <LoginRoute />
        </PlatformProvider>
      ));

      expect(await screen.findByText('This feature requires Agent Harbor Platform')).toBeTruthy();
      // The sign-in form (a platform-only feature) must NOT render in local mode.
      await waitFor(() => expect(screen.queryByRole('button', { name: 'Sign In' })).toBeNull());
    });
  });
});
