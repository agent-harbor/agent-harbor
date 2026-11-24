/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's theme chooser (specs/Design-System/WebUI/settings.md
 * SET-51, Themes.md THM-5): the General tab shows the same theme list as the
 * hamburger menu's Theme submenu (top-bar.md TOP-64), as a radio group of
 * preview cards, and both share the one `ui.theme` state.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';

import { useTheme } from '../../../contexts/ThemeContext';
import { HamburgerMenu } from '../../../components/layout/HamburgerMenu';
import { SYSTEM_THEME_LABEL, THEMES, themeLabel } from '@agent-harbor/webui-shared/lib/themes';
import Settings from '../settings';

function renderSettingsWithMenu() {
  const history = createMemoryHistory();
  history.set({ value: '/settings' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route
          path="/settings"
          component={() => (
            <>
              <HamburgerMenu sections={[]} isActive={() => false} />
              <Settings />
            </>
          )}
        />
      </MemoryRouter>
    </MetaProvider>
  ));
}

const group = () => screen.getByRole('radiogroup', { name: 'Theme' });
const card = (id: string) => screen.getByTestId(`settings-theme-${id}`);
const root = () => document.documentElement;

describe('Settings theme chooser (SET-51)', () => {
  afterEach(() => {
    useTheme().setSetting('system');
    localStorage.clear();
    cleanup();
  });

  it('set_51_general_tab_shows_the_theme_list_as_a_radio_group_and_no_select', () => {
    renderSettingsWithMenu();
    expect(screen.queryByTestId('settings-theme-select')).toBeNull();
    const radios = within(group()).getAllByRole('radio');
    expect(radios.map(radio => radio.getAttribute('aria-label'))).toEqual([
      SYSTEM_THEME_LABEL,
      ...THEMES.map(themeLabel),
    ]);
    // One tab stop: the checked card.
    expect(radios.filter(radio => radio.getAttribute('tabindex') === '0')).toEqual([
      card('system'),
    ]);
    expect(card('system').getAttribute('aria-checked')).toBe('true');
    // Each card carries the live preview of its theme.
    expect(within(card('fjord')).getByTestId('theme-preview-fjord')).toBeTruthy();
  });

  it('set_51_arrow_keys_move_and_choose_wrapping_and_space_chooses', () => {
    renderSettingsWithMenu();
    card('system').focus();
    fireEvent.keyDown(card('system'), { key: 'ArrowRight' });
    expect(document.activeElement).toBe(card('dark'));
    expect(card('dark').getAttribute('aria-checked')).toBe('true');
    expect(card('dark').getAttribute('tabindex')).toBe('0');
    expect(card('system').getAttribute('tabindex')).toBe('-1');
    expect(localStorage.getItem('ah.ui.theme')).toBe('dark');

    fireEvent.keyDown(card('dark'), { key: 'ArrowDown' });
    expect(document.activeElement).toBe(card('light'));
    expect(root().getAttribute('data-theme')).toBe('light');
    expect(root().classList.contains('light')).toBe(true);

    fireEvent.keyDown(card('light'), { key: 'ArrowLeft' });
    fireEvent.keyDown(card('dark'), { key: 'ArrowUp' });
    expect(document.activeElement).toBe(card('system'));
    // Wrapping: before the first is the last.
    fireEvent.keyDown(card('system'), { key: 'ArrowUp' });
    const last = THEMES[THEMES.length - 1]!.id;
    expect(document.activeElement).toBe(card(last));
    expect(root().getAttribute('data-theme')).toBe(last);
    fireEvent.keyDown(card(last), { key: 'Home' });
    expect(document.activeElement).toBe(card('system'));

    card('onyx').focus();
    fireEvent.keyDown(card('onyx'), { key: ' ' });
    expect(card('onyx').getAttribute('aria-checked')).toBe('true');
    expect(localStorage.getItem('ah.ui.theme')).toBe('onyx');
  });

  it('set_51_a_choice_in_settings_is_checked_in_the_menu_and_back', () => {
    renderSettingsWithMenu();
    fireEvent.click(card('fjord'));
    expect(root().getAttribute('data-theme')).toBe('fjord');

    fireEvent.click(screen.getByRole('button', { name: 'Menu' }));
    expect(screen.getByTestId('nav-menu-theme-current').textContent).toBe('Fjord');
    fireEvent.click(screen.getByTestId('nav-menu-theme'));
    const menu = screen.getByRole('menu', { name: 'Theme' });
    const checked = within(menu)
      .getAllByRole('menuitemradio')
      .filter(item => item.getAttribute('aria-checked') === 'true');
    expect(checked).toEqual([screen.getByTestId('nav-menu-theme-fjord')]);

    // And a pick in the menu checks the card on the page.
    fireEvent.click(screen.getByTestId('nav-menu-theme-daylight'));
    expect(card('daylight').getAttribute('aria-checked')).toBe('true');
    expect(card('fjord').getAttribute('aria-checked')).toBe('false');
    expect(card('daylight').getAttribute('tabindex')).toBe('0');
  });
});
