/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The "Account limits" entry (Account-Limits-Dashboard AL46, as moved by
 * specs/WebUI-Task-Details-Page.md TDP-AREQ6): it no longer takes room in the
 * top bar; it is an entry of the hamburger menu that links to
 * /portal/account-limits, and following it shows that route.
 *
 * Unlike `Navbar.test.tsx`, which replaces the router, this file renders the
 * real Navbar inside the real `MemoryRouter`, so the click is routed as in
 * the app. Mock justification: `ExecutorSummary` is replaced by an empty
 * element because it polls the executors API, which this test does not
 * serve and which has nothing to do with the entry.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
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

const openMenu = () => {
  fireEvent.click(screen.getByRole('button', { name: 'Menu' }));
  return screen.getByTestId('nav-hamburger-menu-panel');
};

describe('Account limits menu entry (AL46, TDP-AREQ6)', () => {
  afterEach(() => {
    cleanup();
  });

  it('is not in the top bar and is a named link in the opened menu', () => {
    renderAt('/');
    expect(
      within(screen.getByRole('banner')).queryByRole('link', { name: 'Account limits' }),
    ).toBeNull();
    const link = within(openMenu()).getByRole('link', { name: 'Account limits' });
    expect(link.getAttribute('href')).toBe('/portal/account-limits');
    expect(link.getAttribute('data-testid')).toBe('nav-menu-portal/account-limits');
    expect(link.getAttribute('aria-current')).toBeNull();
  });

  it('opens the account limits page when followed, and marks it current', async () => {
    const history = renderAt('/');
    expect(screen.getByTestId('route-marker').textContent).toBe('tasks');
    fireEvent.click(within(openMenu()).getByRole('link', { name: 'Account limits' }));
    expect(await screen.findByText('account-limits')).toBeTruthy();
    expect(history.get()).toBe('/portal/account-limits');
    expect(
      within(openMenu()).getByRole('link', { name: 'Account limits' }).getAttribute('aria-current'),
    ).toBe('page');
  });
});
