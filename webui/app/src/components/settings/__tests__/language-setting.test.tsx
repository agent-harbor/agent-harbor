/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → General → Language (specs/Localization.md § WebUI, "Language
 * picker"): each language named in its own language, a machine-translated
 * one labelled "beta", and while one is shown a link to report translation
 * problems.
 *
 * Mocks, and why: the build has no translated catalog yet, so lib/l10n-catalogs
 * is replaced by two small ones, one machine-translated and one
 * native-reviewed.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { setLocaleSetting, TRANSLATION_FEEDBACK_URL } from '../../../lib/interface-language';
import { LanguageSetting } from '../LanguageSetting';

vi.mock('../../../lib/l10n-catalogs', () => ({
  appCatalogs: { de: { app: {} }, bg: { app: {} } },
  catalogReviews: { de: 'machine', bg: 'native' },
}));

beforeEach(() => {
  localStorage.clear();
  vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US']);
  setLocaleSetting('auto', { fromAccount: true });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const options = () =>
  Array.from(screen.getByTestId('settings-language').querySelectorAll('option')).map(o => [
    o.value,
    o.textContent,
  ]);

describe('the language picker', () => {
  it('names each language in its own language and labels machine translations beta', () => {
    render(() => <LanguageSetting />);
    expect(options()).toEqual([
      ['auto', 'Browser language'],
      ['en', 'English'],
      ['bg', 'български'],
      ['de', 'Deutsch (beta)'],
      ['en-XA', expect.any(String)],
      ['ar-XB', expect.any(String)],
    ]);
    expect((screen.getByTestId('settings-language') as HTMLSelectElement).value).toBe('auto');
    expect(screen.queryByTestId('settings-language-beta')).toBeNull();
  });

  it('links to translation feedback while a beta language is shown, and only then', async () => {
    render(() => <LanguageSetting />);
    const select = screen.getByTestId('settings-language') as HTMLSelectElement;
    fireEvent.change(select, { target: { value: 'de' } });
    const link = await screen.findByTestId('settings-language-feedback');
    expect(link.getAttribute('href')).toBe(TRANSLATION_FEEDBACK_URL);
    expect(localStorage.getItem('ah.ui.locale')).toBe('de');

    // Native-reviewed: no note (negative control).
    fireEvent.change(select, { target: { value: 'bg' } });
    expect(screen.queryByTestId('settings-language-beta')).toBeNull();
  });

  it('keeps a language chosen on another device selectable', () => {
    setLocaleSetting('fr', { fromAccount: true });
    render(() => <LanguageSetting />);
    const select = screen.getByTestId('settings-language') as HTMLSelectElement;
    expect(select.value).toBe('fr');
    expect(options().at(-1)).toEqual(['fr', 'français']);
  });
});
