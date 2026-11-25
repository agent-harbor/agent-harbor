/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The theme step of first-run onboarding (specs/Design-System/Themes.md
 * THM-9) on the `/welcome` page: skipped when the account already has a
 * theme, otherwise the one ThemeList as a radio group, and "Continue" writes
 * the choice and goes on.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@solidjs/testing-library';

import { THEMES } from '@agent-harbor/webui-shared/lib/themes';

import { useTheme } from '../../../contexts/ThemeContext';
import type { AccountThemeState } from '../../../lib/theme-account-sync';
import { WelcomePageView } from '../WelcomePageView';
import { createWelcomePageVM, welcomeNext } from '../welcome-page-vm';

afterEach(cleanup);

function renderWelcome(account: AccountThemeState, next: string | undefined = '/portal') {
  const navigate = vi.fn();
  const commit = vi.fn(async () => undefined);
  const vm = createWelcomePageVM({ readAccount: async () => account, commit, navigate, next });
  render(() => <WelcomePageView vm={vm} />);
  return { navigate, commit };
}

describe('/welcome (THM-9)', () => {
  it('goes straight on when the account already has a theme (THM-9d)', async () => {
    const { navigate } = renderWelcome('set');
    await vi.waitFor(() => expect(navigate).toHaveBeenCalledWith('/portal', { replace: true }));
    expect(screen.queryByTestId('onboarding-theme-step')).toBeNull();
  });

  it('asks with the one theme list when the account has none', async () => {
    renderWelcome('unset');
    const list = await screen.findByRole('radiogroup', { name: 'Choose a theme' });
    expect(within(list).getAllByRole('radio')).toHaveLength(THEMES.length + 1);
    expect(screen.getByTestId('onboarding-theme-description').textContent).toContain(
      'everywhere you sign in',
    );
  });

  it('says the choice stays on this computer when there is no account (THM-9a)', async () => {
    renderWelcome('unavailable');
    await screen.findByTestId('onboarding-theme-step');
    expect(screen.getByTestId('onboarding-theme-description').textContent).toContain(
      'Saved on this computer',
    );
  });

  it('a card applies the theme; Continue writes it and goes to next (THM-9c)', async () => {
    const { navigate, commit } = renderWelcome('unset');
    fireEvent.click(await screen.findByTestId('onboarding-theme-fjord'));
    expect(useTheme().setting()).toBe('fjord');
    expect(document.documentElement.getAttribute('data-theme')).toBe('fjord');
    fireEvent.click(screen.getByTestId('welcome-continue'));
    expect(commit).toHaveBeenCalledOnce();
    expect(navigate).toHaveBeenCalledWith('/portal');
  });

  it('only follows a next that is a path of this app', () => {
    expect(welcomeNext('/portal')).toBe('/portal');
    expect(welcomeNext('https://evil.example')).toBe('/');
    expect(welcomeNext('//evil.example')).toBe('/');
    expect(welcomeNext(undefined)).toBe('/');
  });
});
