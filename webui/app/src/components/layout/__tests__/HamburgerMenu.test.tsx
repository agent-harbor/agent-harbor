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
 * The bar's executor button reads the stand-in executor-summary service.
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
import { createStandInExecutorSummary } from '../../../stand-ins/executors';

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
      <Navbar executors={createStandInExecutorSummary()} />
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

  // top-bar.md TOP-64: the theme picker, a cascading submenu persisted as `ui.theme`.
  async function openPanel() {
    renderHome();
    fireEvent.click(button());
    await waitFor(() => expect(panel()).not.toBeNull());
    return screen.getByTestId('nav-menu-theme');
  }
  const submenu = () => screen.queryByRole('menu', { name: 'Theme' });
  const items = () => within(submenu()!).getAllByRole('menuitemradio');

  it('top_64_theme_row_opens_a_menu_of_system_then_every_theme_with_the_choice_checked', async () => {
    const row = await openPanel();
    expect(row.getAttribute('aria-haspopup')).toBe('menu');
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('System → Graphite');
    expect(submenu()).toBeNull();
    fireEvent.click(row);
    expect(row.getAttribute('aria-expanded')).toBe('true');
    expect(row.getAttribute('aria-controls')).toBe(submenu()!.id);
    expect(items().map(item => item.getAttribute('aria-label'))).toEqual([
      SYSTEM_THEME_LABEL,
      ...THEMES.map(themeLabel),
    ]);
    expect(items().filter(item => item.getAttribute('aria-checked') === 'true')).toEqual([
      items()[0],
    ]);
    // A click (Enter, Space) on the row focuses the checked theme.
    expect(document.activeElement).toBe(items()[0]);
    // Each item carries a live preview scoped to its theme, the light class with a light base.
    const daylight = within(screen.getByTestId('nav-menu-theme-daylight')).getByTestId(
      'theme-preview-daylight',
    );
    expect(daylight.getAttribute('data-theme')).toBe('daylight');
    expect(daylight.classList.contains('light')).toBe(true);
    expect(daylight.getAttribute('aria-hidden')).toBe('true');
    const fjord = screen.getByTestId('theme-preview-fjord');
    expect(fjord.classList.contains('light')).toBe(false);
    // Wide: beside the panel, not inside it.
    expect(submenu()!.getAttribute('data-placement')).toBe('right');
    expect(panel()!.contains(submenu())).toBe(false);
  });

  it('top_64_submenu_keyboard_right_opens_arrows_move_left_and_escape_return', async () => {
    const row = await openPanel();
    row.focus();
    fireEvent.keyDown(row, { key: 'ArrowRight' });
    expect(submenu()).not.toBeNull();
    const all = items();
    expect(all.every(item => item.getAttribute('tabindex') === '-1')).toBe(true);
    expect(document.activeElement).toBe(all[0]);
    fireEvent.keyDown(all[0]!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(all[1]);
    fireEvent.keyDown(all[1]!, { key: 'ArrowUp' });
    fireEvent.keyDown(all[0]!, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(all.at(-1));
    fireEvent.keyDown(all.at(-1)!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(all[0]);
    fireEvent.keyDown(all[0]!, { key: 'End' });
    expect(document.activeElement).toBe(all.at(-1));
    fireEvent.keyDown(all.at(-1)!, { key: 'Home' });
    expect(document.activeElement).toBe(all[0]);
    // ← closes back to the row; the panel stays open.
    fireEvent.keyDown(all[0]!, { key: 'ArrowLeft' });
    expect(submenu()).toBeNull();
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(document.activeElement).toBe(row);
    expect(panel()).not.toBeNull();
    // Escape in the submenu closes only the submenu ...
    fireEvent.keyDown(row, { key: 'ArrowRight' });
    fireEvent.keyDown(items()[0]!, { key: 'Escape' });
    expect(submenu()).toBeNull();
    expect(document.activeElement).toBe(row);
    expect(panel()).not.toBeNull();
    // ... and Escape again (on the row) the whole menu.
    fireEvent.keyDown(row, { key: 'Escape' });
    expect(panel()).toBeNull();
    expect(document.activeElement).toBe(button());
  });

  it('top_64_enter_and_space_pick_a_theme_apply_and_save_it_and_keep_the_menu_open', async () => {
    const row = await openPanel();
    fireEvent.keyDown(row, { key: 'ArrowRight' });
    const root = document.documentElement;
    const fjord = screen.getByTestId('nav-menu-theme-fjord');
    fjord.focus();
    fireEvent.keyDown(fjord, { key: 'Enter' });
    expect(root.getAttribute('data-theme')).toBe('fjord');
    expect(root.classList.contains('light')).toBe(false);
    expect(localStorage.getItem('ah.ui.theme')).toBe('fjord');
    expect(fjord.getAttribute('aria-checked')).toBe('true');
    expect(items().filter(item => item.getAttribute('aria-checked') === 'true')).toEqual([fjord]);
    expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('Fjord');
    expect(submenu()).not.toBeNull();
    expect(document.activeElement).toBe(fjord);

    // A light-based theme carries the `light` class for the `.light` rules.
    const daylight = screen.getByTestId('nav-menu-theme-daylight');
    daylight.focus();
    fireEvent.keyDown(daylight, { key: ' ' });
    expect(root.getAttribute('data-theme')).toBe('daylight');
    expect(root.classList.contains('light')).toBe(true);

    fireEvent.click(screen.getByTestId('nav-menu-theme-system'));
    // `system` on a dark OS is Graphite (Themes.md THM-5a).
    expect(root.getAttribute('data-theme')).toBe('graphite');
    expect(root.classList.contains('light')).toBe(false);
    expect(localStorage.getItem('ah.ui.theme')).toBe('system');

    // Reopened, the submenu focuses the checked theme.
    screen.getByTestId('nav-menu-theme-onyx').focus();
    fireEvent.keyDown(document.activeElement!, { key: 'Enter' });
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowLeft' });
    fireEvent.keyDown(row, { key: 'ArrowRight' });
    expect(document.activeElement).toBe(screen.getByTestId('nav-menu-theme-onyx'));
  });

  it('top_64_hovering_the_row_opens_the_submenu_and_another_entry_closes_it', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const row = await openPanel();
      fireEvent.pointerOver(row, { pointerType: 'mouse' });
      expect(submenu()).not.toBeNull();
      // Hovering opens without taking focus.
      expect(submenu()!.contains(document.activeElement)).toBe(false);
      const link = within(panel()!).getAllByRole('link')[0]!;
      fireEvent.pointerOver(link, { pointerType: 'mouse' });
      expect(submenu()).not.toBeNull();
      vi.advanceTimersByTime(300);
      expect(submenu()).toBeNull();
      expect(panel()).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('top_64_on_a_narrow_screen_the_submenu_opens_in_place', async () => {
    vi.stubGlobal('innerWidth', 360);
    const row = await openPanel();
    // Hovering does not open it in place (the rows would move under the pointer).
    fireEvent.pointerOver(row, { pointerType: 'mouse' });
    expect(submenu()).toBeNull();
    fireEvent.click(row);
    expect(submenu()!.getAttribute('data-placement')).toBe('inline');
    expect(panel()!.contains(submenu())).toBe(true);
    expect(document.activeElement).toBe(items()[0]);
    // The same keys; ↓ stays in the submenu, not the panel's links.
    fireEvent.keyDown(items()[0]!, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(items()[1]);
    fireEvent.keyDown(items()[1]!, { key: 'ArrowLeft' });
    expect(submenu()).toBeNull();
    expect(document.activeElement).toBe(row);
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
    // Neon Cyan is no longer what `system` shows on a dark OS (Themes.md THM-5a)...
    applyTheme('dark');
    await waitFor(() =>
      expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('Neon Cyan'),
    );
    // ...Graphite is.
    applyTheme('graphite');
    await waitFor(() =>
      expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('System → Graphite'),
    );
  });
});
