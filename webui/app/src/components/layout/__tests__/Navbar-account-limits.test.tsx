/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The top bar's "Account limits" entry (Account-Limits-Dashboard AL46): the
 * tasks view's Navbar links to /portal/account-limits, and following the link
 * shows that route. The entry is the nav registry's pinned portal link
 * (`getHomePinnedPortalNavItems`, in the "Portal" group beside the AL47
 * "Portal pages" menu), under the default local capabilities the app has
 * without a platform server.
 *
 * Unlike `Navbar.test.tsx`, which replaces the router, this file renders the
 * real Navbar inside the real `MemoryRouter`, so the click is routed as in
 * the app. Mock justification: `ExecutorSummary` is replaced by an empty
 * element because it polls the executors API, which this test does not
 * serve and which has nothing to do with the entry.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';

import { BreadcrumbProvider } from '../../../contexts/BreadcrumbContext';
import { Navbar } from '../Navbar';

vi.mock('../ExecutorSummary', () => ({
  ExecutorSummary: () => <div data-testid="executor-summary" />,
}));

function renderAt(path: string) {
  const history = createMemoryHistory();
  history.set({ value: path });
  const Shell = (props: { marker: string }) => (
    <BreadcrumbProvider>
      <Navbar />
      <p data-testid="route-marker">{props.marker}</p>
    </BreadcrumbProvider>
  );
  render(() => (
    <MemoryRouter history={history}>
      <Route path="/" component={() => <Shell marker="tasks" />} />
      <Route path="/portal/account-limits" component={() => <Shell marker="account-limits" />} />
    </MemoryRouter>
  ));
  return history;
}

describe('Navbar Account limits entry (AL46)', () => {
  afterEach(() => {
    cleanup();
  });

  it('is a named link in the primary navigation to the account limits page', () => {
    renderAt('/');
    const nav = screen.getByRole('navigation', { name: 'Primary' });
    const portal = screen.getByRole('group', { name: 'Portal' });
    const link = screen.getByRole('link', { name: 'Account limits' });
    expect(nav.contains(portal)).toBe(true);
    expect(portal.contains(link)).toBe(true);
    expect(link.getAttribute('href')).toBe('/portal/account-limits');
    expect(link.getAttribute('data-testid')).toBe('nav-portal-account-limits');
    expect(link.getAttribute('aria-current')).toBeNull();
  });

  it('opens the account limits page when followed', async () => {
    const history = renderAt('/');
    expect(screen.getByTestId('route-marker').textContent).toBe('tasks');
    fireEvent.click(screen.getByRole('link', { name: 'Account limits' }));
    expect(await screen.findByText('account-limits')).toBeTruthy();
    expect(history.get()).toBe('/portal/account-limits');
    expect(screen.getByRole('link', { name: 'Account limits' }).getAttribute('aria-current')).toBe(
      'page',
    );
  });
});
