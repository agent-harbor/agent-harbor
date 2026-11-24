/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home screen's "Portal" menu (specs/WebUI-PRD.md § "Portal navigation
 * from the home screen", Account-Limits-Dashboard AL47): the tasks view's top
 * bar offers every portal page the portal sidebar shows for the deployment,
 * each entry reaches its page, and the menu works from the keyboard.
 *
 * The real Navbar, PortalMenu and nav registry render inside the real
 * `MemoryRouter` and the real `PlatformProvider`, which reads the deployment's
 * capabilities from `GET /api/v1/platform/capabilities` as in the app; the
 * test answers that request (and `/api/v1/user/me` for the hosted mode) by
 * stubbing `fetch`, the only way to choose a deployment mode without a server.
 * `ExecutorSummary` is replaced by an empty element because it polls the
 * executors API, which has nothing to do with the menu. The capability sets
 * and the user are invented fixtures.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { For, type JSX } from 'solid-js';

import { BreadcrumbProvider } from '../../../contexts/BreadcrumbContext';
import { PlatformProvider, type PlatformCapabilities } from '../../../contexts/PlatformContext';
import { resetLoginRedirectLatch } from '../../../lib/auth-redirect';
import { getAllPortalNavItems, getPortalNavSections } from '../../../lib/nav-registry';
import { Navbar } from '../Navbar';

vi.mock('../ExecutorSummary', () => ({
  ExecutorSummary: () => <div data-testid="executor-summary" />,
}));

const LOCAL: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

const HOSTED_EVERYTHING: PlatformCapabilities = {
  mode: 'hosted',
  auth: true,
  billing: true,
  teams: true,
  managedExecutors: true,
  byoExecutors: true,
  orgAccess: true,
  pdfExport: true,
};

const SELF_HOSTED_TEAMS: PlatformCapabilities = {
  ...LOCAL,
  mode: 'self_hosted',
  auth: true,
  teams: true,
};

function serveCapabilities(capabilities: PlatformCapabilities) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = input.toString();
      if (url === '/api/v1/platform/capabilities') {
        return new Response(JSON.stringify(capabilities), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url === '/api/v1/user/me') {
        return new Response(JSON.stringify({ id: 'u-al47', email: 'al47@example.invalid' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response('{}', { status: 404 });
    }),
  );
}

/** Renders the home screen at `/`, with a marker route for every portal page. */
async function renderHome(capabilities: PlatformCapabilities) {
  serveCapabilities(capabilities);
  const history = createMemoryHistory();
  history.set({ value: '/' });
  const Shell = (props: { marker: string }) => (
    <BreadcrumbProvider>
      <Navbar />
      <p data-testid="route-marker">{props.marker}</p>
    </BreadcrumbProvider>
  );
  render(() => (
    <PlatformProvider>
      <MemoryRouter history={history}>
        <Route path="/" component={() => <Shell marker="tasks" />} />
        <For each={getAllPortalNavItems()}>
          {item => <Route path={item.href} component={() => <Shell marker={item.href} />} />}
        </For>
      </MemoryRouter>
    </PlatformProvider>
  ));
  const fetchMock = vi.mocked(fetch);
  await waitFor(() => expect(fetchMock).toHaveBeenCalledWith('/api/v1/platform/capabilities'));
  if (capabilities.mode !== 'local') {
    await waitFor(() =>
      expect(fetchMock).toHaveBeenCalledWith('/api/v1/user/me', expect.anything()),
    );
  }
  return history;
}

const menuButton = () => screen.getByRole('button', { name: 'Menu' });
const panel = () => document.getElementById(menuButton().getAttribute('aria-controls')!);
/** The portal pages in the menu, by name (the app's own destinations are not portal pages). */
const portalLinks = () =>
  within(panel()!)
    .getAllByRole('link')
    .filter(link => (link.getAttribute('href') ?? '').startsWith('/portal'));
const menuLinkNames = () => portalLinks().map(link => link.textContent?.trim());
/** The menu's link to `href`; names repeat (two Dashboards, two Settings), hrefs do not. */
const linkTo = (href: string) =>
  within(panel()!)
    .getAllByRole('link')
    .find(link => link.getAttribute('href') === href) ?? null;

/** The sidebar's link names for the capabilities, in sidebar order. */
const sidebarNames = (capabilities: PlatformCapabilities) =>
  getPortalNavSections(capabilities).flatMap(section => section.items.map(item => item.name));

async function openMenu() {
  fireEvent.click(menuButton());
  await waitFor(() => expect(panel()).not.toBeNull());
}

describe('Hamburger menu portal pages (AL47, TDP-AREQ6)', () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    resetLoginRedirectLatch();
  });

  it('is a collapsed disclosure button in the top bar, and the bar itself links to no portal page', async () => {
    await renderHome(LOCAL);
    const bar = screen.getByRole('banner');
    expect(bar.contains(menuButton())).toBe(true);
    expect(menuButton().getAttribute('aria-expanded')).toBe('false');
    expect(panel()).toBeNull();
    expect(within(bar).queryByRole('link', { name: 'Account limits' })).toBeNull();
    expect(within(bar).queryByRole('group', { name: 'Portal' })).toBeNull();
  });

  it('in local mode lists exactly the pages the local sidebar shows', async () => {
    await renderHome(LOCAL);
    await openMenu();
    expect(menuButton().getAttribute('aria-expanded')).toBe('true');
    expect(menuLinkNames()).toEqual(['Credentials', 'Account limits', 'Documentation']);
    expect(menuLinkNames()).toEqual(sidebarNames(LOCAL));
  });

  it('in a self-hosted deployment with teams lists the team pages and no hosted-only page', async () => {
    await renderHome(SELF_HOSTED_TEAMS);
    // The open panel follows the capabilities as they resolve. (Clicking
    // inside `waitFor` would loop: each click mutates the DOM, which re-runs
    // the callback.)
    await openMenu();
    await waitFor(() =>
      expect(within(panel()!).queryByRole('link', { name: 'Members' })).not.toBeNull(),
    );
    expect(menuLinkNames()).toEqual(sidebarNames(SELF_HOSTED_TEAMS));
    for (const hidden of ['Dashboard', 'API Keys', 'Usage', 'Support', 'Invoices', 'Executors']) {
      expect(menuLinkNames()).not.toContain(hidden);
    }
  });

  it('in a hosted deployment with every capability lists every portal page, by section', async () => {
    await renderHome(HOSTED_EVERYTHING);
    // The open panel follows the capabilities as they resolve. (Clicking
    // inside `waitFor` would loop: each click mutates the DOM, which re-runs
    // the callback.)
    await openMenu();
    await waitFor(() => expect(linkTo('/portal')).not.toBeNull());
    expect(menuLinkNames()).toEqual(getAllPortalNavItems().map(item => item.name));
    expect(menuLinkNames()).toHaveLength(15);
    for (const title of ['Organization', 'Compute', 'Billing']) {
      expect(within(panel()!).getByRole('list', { name: title })).toBeTruthy();
    }
  });

  // One test per entry: fifteen navigations in one test took about 2 s alone
  // and crossed the 5 s test timeout under the full suite's load.
  it.each(getAllPortalNavItems().map(item => [item.name, item] as const))(
    'the %s entry opens its page and closes the menu',
    async (_name, item) => {
      const history = await renderHome(HOSTED_EVERYTHING);
      // The open panel follows the capabilities as they resolve. (Clicking
      // inside `waitFor` would loop: each click mutates the DOM, which re-runs
      // the callback.)
      await openMenu();
      await waitFor(() => expect(linkTo(item.href)).not.toBeNull());
      const link = linkTo(item.href)!;
      expect(link).not.toBeNull();
      fireEvent.click(link);
      await waitFor(() => expect(screen.getByTestId('route-marker').textContent).toBe(item.href));
      expect(history.get()).toBe(item.href);
      expect(panel()).toBeNull();
      await openMenu();
      expect(linkTo(item.href)!.getAttribute('aria-current')).toBe('page');
      fireEvent.click(menuButton());
      expect(panel()).toBeNull();
    },
  );

  it('opens and moves with the keyboard, and Escape returns focus to the button', async () => {
    await renderHome(LOCAL);
    const button = menuButton();
    button.focus();

    fireEvent.keyDown(button, { key: 'ArrowDown' });
    expect(button.getAttribute('aria-expanded')).toBe('true');
    // The arrow-key order: the links, then the Theme row (top-bar.md TOP-64).
    const links = [
      ...within(panel()!).getAllByRole('link'),
      within(panel()!).getByTestId('nav-menu-theme'),
    ];
    const last = links.length - 1;
    expect(document.activeElement).toBe(links[0]);

    fireEvent.keyDown(links[0]!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(links[1]);
    fireEvent.keyDown(links[1]!, { key: 'End' });
    expect(document.activeElement).toBe(links[last]);
    fireEvent.keyDown(links[last]!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(links[0]); // wraps
    fireEvent.keyDown(links[0]!, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(links[last]); // wraps back
    fireEvent.keyDown(links[last]!, { key: 'Home' });
    expect(document.activeElement).toBe(links[0]);

    fireEvent.keyDown(links[0]!, { key: 'Escape' });
    expect(panel()).toBeNull();
    expect(button.getAttribute('aria-expanded')).toBe('false');
    expect(document.activeElement).toBe(button);

    fireEvent.keyDown(button, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(within(panel()!).getByTestId('nav-menu-theme'));
    fireEvent.keyDown(button, { key: 'Escape' });
    expect(panel()).toBeNull();
  });

  it('closes when the route changes under a top bar that stays mounted', async () => {
    // The app's `(app)` layout keeps one Navbar across `/`, `/analytics` and
    // `/settings`, so a navigation that is not a click on an entry (browser
    // Back, a keyboard shortcut, a programmatic redirect) must close the menu
    // too, or it stays open over the next page.
    serveCapabilities(LOCAL);
    const history = createMemoryHistory();
    history.set({ value: '/' });
    const Layout = (props: { children?: JSX.Element }) => (
      <BreadcrumbProvider>
        <Navbar />
        {props.children}
      </BreadcrumbProvider>
    );
    render(() => (
      <PlatformProvider>
        <MemoryRouter history={history} root={Layout}>
          <Route path="/" component={() => <p data-testid="route-marker">tasks</p>} />
          <Route path="/analytics" component={() => <p data-testid="route-marker">analytics</p>} />
        </MemoryRouter>
      </PlatformProvider>
    ));
    const button = menuButton();
    button.focus();
    fireEvent.keyDown(button, { key: 'ArrowDown' });
    expect(panel()).not.toBeNull();

    history.set({ value: '/analytics' });
    await waitFor(() => expect(screen.getByTestId('route-marker').textContent).toBe('analytics'));
    expect(menuButton()).toBe(button); // the same top bar, not a remount
    expect(panel()).toBeNull();
    expect(button.getAttribute('aria-expanded')).toBe('false');
  });

  it('closes when focus leaves it or a pointer presses outside it', async () => {
    await renderHome(LOCAL);
    await openMenu();
    const outside = screen.getByTestId('route-marker');
    fireEvent.focusOut(within(panel()!).getAllByRole('link').at(-1)!, { relatedTarget: outside });
    expect(panel()).toBeNull();

    await openMenu();
    fireEvent.focusOut(menuButton(), { relatedTarget: within(panel()!).getAllByRole('link')[0] });
    expect(panel()).not.toBeNull(); // focus moved inside: stays open

    fireEvent.pointerDown(screen.getByTestId('route-marker'));
    expect(panel()).toBeNull();
    expect(menuButton().getAttribute('aria-expanded')).toBe('false');
  });
});
