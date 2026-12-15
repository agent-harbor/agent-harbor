/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The interface language in the browser (specs/Localization.md § WebUI) and
 * its account sync (the REST `locale` field): the setting applies at once,
 * is saved with the `ah-locale` cookie server rendering reads, reaches the
 * account, and a page pinned by `?locale=` changes neither.
 *
 * Mocks, and why: the build's catalogs (lib/l10n-catalogs, served by the l10n
 * Vite plugin from webui/l10n) hold no translated locale yet, so the module
 * is replaced by two small catalogs, one machine-translated and one
 * native-reviewed; the account service is an in-memory one, as in
 * account-preference-sync.test.ts.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { cookieLocale, currentLocalizer } from '@agent-harbor/webui-shared/l10n';

import type { AccountPreferenceService } from '../account-preference-sync';
import {
  localeSetting,
  nativeLanguageName,
  offeredLocales,
  onLocaleChoice,
  setLocaleSetting,
  startInterfaceLanguage,
} from '../interface-language';
import {
  createLiveLocalePreferenceService,
  knownLocaleSetting,
  startLocaleAccountSync,
} from '../locale-account-sync';

vi.mock('../l10n-catalogs', () => ({
  appCatalogs: { de: { app: {} }, bg: { app: {} } },
  catalogReviews: { de: 'machine', bg: 'native' },
}));

function clearCookie(): void {
  document.cookie = 'ah-locale=; Path=/; Max-Age=0';
}

function setUrl(search: string): void {
  window.history.replaceState(null, '', `/settings${search}`);
}

function setBrowserLanguages(languages: string[]): void {
  vi.spyOn(navigator, 'languages', 'get').mockReturnValue(languages);
}

beforeEach(() => {
  localStorage.clear();
  clearCookie();
  setUrl('');
  setBrowserLanguages(['en-US']);
});

afterEach(() => {
  setLocaleSetting('auto', { fromAccount: true });
  vi.restoreAllMocks();
});

describe('the interface language setting', () => {
  it('offers English, the built locales (machine ones as beta) and, in development, the pseudo-locales', () => {
    expect(offeredLocales()).toEqual([
      { tag: 'en', beta: false },
      { tag: 'bg', beta: false },
      { tag: 'de', beta: true },
      { tag: 'en-XA', beta: false },
      { tag: 'ar-XB', beta: false },
    ]);
    expect(nativeLanguageName('de')).toBe('Deutsch');
    expect(nativeLanguageName('bg')).toBe('български');
    expect(nativeLanguageName('not a tag')).toBe('not a tag');
  });

  it("applies a choice at once, saves it with the server's cookie and reports it to the sync", () => {
    const heard: string[] = [];
    const stop = onLocaleChoice(value => heard.push(value));
    setLocaleSetting('de');
    stop();
    expect(localeSetting()).toBe('de');
    expect(currentLocalizer().locale).toBe('de');
    expect(document.documentElement.lang).toBe('de');
    expect(localStorage.getItem('ah.ui.locale')).toBe('de');
    // The cookie the next server render reads (request.ts).
    expect(cookieLocale(document.cookie)).toBe('de');
    expect(heard).toEqual(['de']);
  });

  it("auto follows the browser's languages and leaves the server to Accept-Language", () => {
    setBrowserLanguages(['fr-FR', 'bg-BG', 'en']);
    setLocaleSetting('auto');
    expect(currentLocalizer().locale).toBe('bg');
    expect(document.cookie).toContain('ah-locale=auto');
    expect(cookieLocale(document.cookie)).toBeUndefined();
  });

  it('reads a malformed value as auto (negative control)', () => {
    setLocaleSetting('de;');
    expect(localeSetting()).toBe('auto');
    expect(localStorage.getItem('ah.ui.locale')).toBe('auto');
    expect(document.cookie).not.toContain('de%3B');
  });

  it("shows the account's value without saving it again or echoing it back", () => {
    const heard: string[] = [];
    const stop = onLocaleChoice(value => heard.push(value));
    setLocaleSetting('bg', { fromAccount: true });
    stop();
    expect(currentLocalizer().locale).toBe('bg');
    expect(localStorage.getItem('ah.ui.locale')).toBeNull();
    expect(heard).toEqual([]);
  });

  it('a page pinned by ?locale= shows its language but saves and syncs nothing', () => {
    setUrl('?locale=de');
    const heard: string[] = [];
    const stop = onLocaleChoice(value => heard.push(value));
    startInterfaceLanguage();
    expect(currentLocalizer().locale).toBe('de');
    setLocaleSetting('bg');
    stop();
    expect(currentLocalizer().locale).toBe('bg');
    expect(localStorage.getItem('ah.ui.locale')).toBeNull();
    expect(cookieLocale(document.cookie)).toBeUndefined();
    expect(heard).toEqual([]);
  });

  it("starts from the device's copy and renews its cookie", () => {
    localStorage.setItem('ah.ui.locale', 'de');
    startInterfaceLanguage();
    expect(currentLocalizer().locale).toBe('de');
    expect(cookieLocale(document.cookie)).toBe('de');
  });
});

describe('the locale account sync', () => {
  function memoryService(account: { value?: string }): AccountPreferenceService<string> {
    return {
      read: async () => account.value,
      write: async value => {
        account.value = value;
      },
    };
  }

  it('reads auto or a tag from the account and ignores anything else', () => {
    expect(knownLocaleSetting('auto')).toBe('auto');
    expect(knownLocaleSetting('pt-br')).toBe('pt-BR');
    // Never adopted as auto: it would overwrite the device's choice.
    expect(knownLocaleSetting('de;')).toBeUndefined();
    expect(knownLocaleSetting('')).toBeUndefined();
    expect(knownLocaleSetting(42)).toBeUndefined();
  });

  it("adopts the account's language with its device copy and cookie", async () => {
    localStorage.setItem('ah.ui.locale', 'de');
    const account = { value: 'bg' };
    const { sync, stop } = startLocaleAccountSync(memoryService(account), { timeoutMs: 50 });
    await sync!.sync();
    stop();
    expect(currentLocalizer().locale).toBe('bg');
    expect(localStorage.getItem('ah.ui.locale')).toBe('bg');
    expect(cookieLocale(document.cookie)).toBe('bg');
    expect(account.value).toBe('bg');
  });

  it("sends the user's choice to the account", async () => {
    const account: { value?: string } = { value: 'bg' };
    const { sync, stop } = startLocaleAccountSync(memoryService(account), { timeoutMs: 50 });
    await sync!.sync();
    setLocaleSetting('de');
    await vi.waitFor(() => expect(account.value).toBe('de'));
    stop();
  });

  it('never sends a pseudo-locale to the account, nor takes one from it', async () => {
    expect(knownLocaleSetting('en-XA')).toBeUndefined();
    expect(knownLocaleSetting('ar-XB')).toBeUndefined();
    // A device whose copy is a pseudo-locale does not seed an empty account.
    localStorage.setItem('ah.ui.locale', 'en-XA');
    const account: { value?: string } = {};
    const { sync, stop } = startLocaleAccountSync(memoryService(account), { timeoutMs: 50 });
    await sync!.sync();
    expect(account.value).toBeUndefined();
    // Choosing one is not sent; choosing a language is (negative control).
    setLocaleSetting('ar-XB');
    await sync!.sync();
    expect(account.value).toBeUndefined();
    setLocaleSetting('de');
    await vi.waitFor(() => expect(account.value).toBe('de'));
    stop();
  });

  it("keeps a device's pseudo-locale over the account's language, and leaves the account alone", async () => {
    localStorage.setItem('ah.ui.locale', 'en-XA');
    startInterfaceLanguage();
    const account = { value: 'de' };
    const { sync, stop } = startLocaleAccountSync(memoryService(account), { timeoutMs: 50 });
    await sync!.sync();
    await sync!.sync();
    stop();
    expect(currentLocalizer().locale).toBe('en-XA');
    expect(localStorage.getItem('ah.ui.locale')).toBe('en-XA');
    expect(account.value).toBe('de');
  });

  it('does not sync a page pinned by ?locale=', () => {
    setUrl('?locale=de');
    expect(startLocaleAccountSync(memoryService({ value: 'bg' })).sync).toBeUndefined();
  });

  it('the live service reads and writes the locale field alone', async () => {
    const update = vi.fn(async () => ({}));
    const service = createLiveLocalePreferenceService({
      getUserPreferences: async () => ({ theme: 'fjord', locale: 'bg' }),
      updateUserPreferences: update,
    });
    expect(await service.read()).toBe('bg');
    await service.write('de');
    expect(update).toHaveBeenCalledWith({ locale: 'de' });
  });
});
