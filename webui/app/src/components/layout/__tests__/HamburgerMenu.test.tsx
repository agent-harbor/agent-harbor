/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hamburger menu (specs/WebUI-Task-Details-Page.md, TDP-AREQ6 and
 * TDP-AREQ8): the top bar's brand label is a hamburger button whose menu holds
 * every navigation destination, and Portal and Account limits take no room in
 * the bar itself.
 *
 * The real Navbar, nav registry and `PlatformProvider` render inside the real
 * `MemoryRouter`; the test answers the capabilities request by stubbing
 * `fetch`, the only way to choose a deployment mode without a server.
 * `ExecutorSummary` is replaced by an empty element because it polls the
 * executors API, which has nothing to do with the menu.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';

import { BreadcrumbProvider } from '../../../contexts/BreadcrumbContext';
import { PlatformProvider, type PlatformCapabilities } from '../../../contexts/PlatformContext';
import { getAppMenuSections, getPortalNavSections } from '../../../lib/nav-registry';
import { useTheme } from '../../../contexts/ThemeContext';
import {
  applyTheme,
  SYSTEM_THEME_LABEL,
  THEMES,
  themeLabel,
} from '@agent-harbor/webui-shared/lib/themes';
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

function renderHome() {
  vi.stubGlobal(
    'fetch',
    vi.fn(
      async () =>
        new Response(JSON.stringify(LOCAL), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
    ),
  );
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
        <Route path="/portal/account-limits" component={() => <Shell marker="limits" />} />
      </MemoryRouter>
    </PlatformProvider>
  ));
  return history;
}

const button = () => screen.getByRole('button', { name: 'Menu' });
const panel = () => document.getElementById(button().getAttribute('aria-controls')!);

describe('HamburgerMenu', () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    useTheme().setSetting('system');
    localStorage.clear();
  });

  it('tdp_areq8_brand_label_is_replaced_by_a_collapsed_hamburger_button', () => {
    renderHome();
    expect(screen.queryByRole('heading', { name: 'Agent Harbor' })).toBeNull();
    // The name shows only as the workspace crumb (the default workspace's), not as a brand.
    for (const text of screen.queryAllByText('Agent Harbor')) {
      expect(text.closest('button')?.getAttribute('aria-label')).toBe('Workspace: Agent Harbor');
    }
    expect(button().getAttribute('aria-expanded')).toBe('false');
    expect(panel()).toBeNull();
  });

  it('tdp_areq6_no_portal_or_account_limits_link_in_the_top_bar', () => {
    renderHome();
    const bar = screen.getByRole('banner');
    for (const name of ['Portal', 'Portal pages', 'Account limits', 'Analytics', 'Settings']) {
      expect(within(bar).queryByRole('link', { name })).toBeNull();
      expect(within(bar).queryByRole('button', { name })).toBeNull();
    }
  });

  it('tdp_areq8_hamburger_lists_every_registry_destination', async () => {
    renderHome();
    fireEvent.click(button());
    await waitFor(() => expect(panel()).not.toBeNull());
    const hrefs = within(panel()!)
      .getAllByRole('link')
      .map(link => link.getAttribute('href'));
    const expected = getAppMenuSections(LOCAL).flatMap(section =>
      section.items.map(item => item.href),
    );
    expect(hrefs).toEqual(expected);
    // The named destinations of the operator's decision, by name.
    for (const name of [
      'Dashboard',
      'Analytics',
      'Org & Heartbeat',
      'Settings',
      'Account limits',
      'Credentials',
      'Documentation',
    ]) {
      expect(within(panel()!).getByRole('link', { name })).toBeTruthy();
    }
    // Every portal page the portal sidebar shows is reachable.
    for (const item of getPortalNavSections(LOCAL).flatMap(section => section.items)) {
      expect(hrefs).toContain(item.href);
    }
  });

  it('tdp_areq8_following_account_limits_navigates_and_closes_the_menu', async () => {
    const history = renderHome();
    fireEvent.click(button());
    await waitFor(() => expect(panel()).not.toBeNull());
    fireEvent.click(within(panel()!).getByRole('link', { name: 'Account limits' }));
    expect(await screen.findByText('limits')).toBeTruthy();
    expect(history.get()).toBe('/portal/account-limits');
    expect(panel()).toBeNull();
  });

  it('tdp_areq8_keyboard_contract_open_move_wrap_escape', async () => {
    renderHome();
    const trigger = button();
    trigger.focus();
    fireEvent.keyDown(trigger, { key: 'ArrowDown' });
    expect(trigger.getAttribute('aria-expanded')).toBe('true');
    const links = within(panel()!).getAllByRole('link');
    expect(links.length).toBeGreaterThan(3);
    expect(document.activeElement).toBe(links[0]);
    // The Theme row follows the links in the arrow-key order.
    const themeRow = within(panel()!).getByRole('button', { name: /Theme/ });
    fireEvent.keyDown(links[0]!, { key: 'End' });
    expect(document.activeElement).toBe(themeRow);
    fireEvent.keyDown(themeRow, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(links.at(-1));
    fireEvent.keyDown(links.at(-1)!, { key: 'ArrowDown' });
    fireEvent.keyDown(themeRow, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(links[0]);
    fireEvent.keyDown(links[0]!, { key: 'Escape' });
    expect(panel()).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  // top-bar.md TOP-64: the theme picker, persisted as the personal setting `ui.theme`.
  it('top_64_theme_row_lists_system_then_every_theme_with_the_choice_checked', async () => {
    renderHome();
    fireEvent.click(button());
    await waitFor(() => expect(panel()).not.toBeNull());
    const row = screen.getByTestId('nav-menu-theme');
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('System');
    fireEvent.click(row);
    expect(row.getAttribute('aria-expanded')).toBe('true');
    const list = screen.getByTestId('nav-menu-theme-list');
    const options = within(list).getAllByRole('button');
    expect(options.map(option => option.textContent)).toEqual([
      SYSTEM_THEME_LABEL,
      ...THEMES.map(themeLabel),
    ]);
    expect(options.filter(option => option.getAttribute('aria-pressed') === 'true')).toEqual([
      options[0],
    ]);
  });

  it('top_64_picking_a_theme_applies_and_saves_it_and_keeps_the_menu_open', async () => {
    renderHome();
    fireEvent.click(button());
    await waitFor(() => expect(panel()).not.toBeNull());
    fireEvent.click(screen.getByTestId('nav-menu-theme'));
    const root = document.documentElement;

    fireEvent.click(screen.getByTestId('nav-menu-theme-fjord'));
    expect(root.getAttribute('data-theme')).toBe('fjord');
    expect(root.classList.contains('light')).toBe(false);
    expect(localStorage.getItem('ah.ui.theme')).toBe('fjord');
    expect(screen.getByTestId('nav-menu-theme-fjord').getAttribute('aria-pressed')).toBe('true');
    expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('Fjord');
    expect(panel()).not.toBeNull();

    // A light-based theme carries the `light` class for the `.light` rules.
    fireEvent.click(screen.getByTestId('nav-menu-theme-daylight'));
    expect(root.getAttribute('data-theme')).toBe('daylight');
    expect(root.classList.contains('light')).toBe(true);

    fireEvent.click(screen.getByTestId('nav-menu-theme-system'));
    expect(root.getAttribute('data-theme')).toBe('dark');
    expect(root.classList.contains('light')).toBe(false);
    expect(localStorage.getItem('ah.ui.theme')).toBe('system');
  });

  it('top_64_the_menu_shows_the_theme_on_screen_when_it_was_set_from_outside', async () => {
    // Storybook's Theme toolbar (or any host) marks the root directly while
    // the saved choice stays `system`: the menu names the theme on screen.
    renderHome();
    fireEvent.click(button());
    await waitFor(() => expect(panel()).not.toBeNull());
    applyTheme('onyx');
    await waitFor(() =>
      expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('Onyx'),
    );
    expect(localStorage.getItem('ah.ui.theme')).toBeNull();
    applyTheme('dark');
    await waitFor(() =>
      expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('System'),
    );
  });
});
