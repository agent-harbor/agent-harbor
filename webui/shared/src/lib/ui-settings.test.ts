// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `ui.theme` (specs/Design-System/Themes.md): the saved choice, the URL's
// override, the old key's value, and the head script that applies it before
// the first paint.

import { afterEach, describe, expect, it, vi } from 'vitest';

import { applyTheme, resolveTheme, THEMES } from './themes.js';
import {
  hasLocaleUrlOverride,
  parseLocaleSetting,
  readLocaleSetting,
  readSavedLocaleSetting,
  readSidebarSetting,
  readThemeSetting,
  saveLocaleSetting,
  saveSidebarSetting,
  saveThemeSetting,
  themeBootScript,
} from './ui-settings.js';
import { createSidebarPreference } from './sidebar-preference.js';

function fakeStorage(initial: Record<string, string> = {}) {
  const items = new Map(Object.entries(initial));
  return {
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => void items.set(key, value),
    items,
  };
}

function fakeRoot() {
  const attributes = new Map<string, string>();
  const classes = new Set<string>();
  return {
    setAttribute: (name: string, value: string) => void attributes.set(name, value),
    getAttribute: (name: string) => attributes.get(name) ?? null,
    classList: {
      add: (name: string) => void classes.add(name),
      remove: (name: string) => void classes.delete(name),
      toggle: (name: string, on: boolean) => void (on ? classes.add(name) : classes.delete(name)),
      contains: (name: string) => classes.has(name),
    },
  };
}

function stubPage(options: { stored?: Record<string, string>; search?: string; light?: boolean }) {
  const storage = fakeStorage(options.stored);
  const root = fakeRoot();
  vi.stubGlobal('localStorage', storage);
  vi.stubGlobal('location', { search: options.search ?? '' });
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: query.includes('light') && options.light === true,
  }));
  vi.stubGlobal('document', { documentElement: root });
  vi.stubGlobal('window', globalThis);
  return { storage, root };
}

describe('ui.theme', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('defaults to system, which follows the OS between dark and light', () => {
    stubPage({});
    expect(readThemeSetting()).toBe('system');
    // The dark side of `system` is Graphite (Themes.md THM-5a).
    expect(resolveTheme('system', false)).toBe('graphite');
    expect(resolveTheme('system', true)).toBe('light');
  });

  it('reads the saved choice, the URL over it, and the old key as a fallback', () => {
    const { storage } = stubPage({ stored: { 'agent-harbor-theme': 'light' } });
    expect(readThemeSetting()).toBe('light');
    saveThemeSetting('fjord');
    expect(storage.items.get('ah.ui.theme')).toBe('fjord');
    expect(readThemeSetting()).toBe('fjord');
    vi.stubGlobal('location', { search: '?theme=daylight' });
    expect(readThemeSetting()).toBe('daylight');
  });

  it('treats an unknown value as system', () => {
    stubPage({ stored: { 'ah.ui.theme': 'no-such-theme' } });
    expect(readThemeSetting()).toBe('system');
  });

  it('marks the root with data-theme, and light for a light-based theme', () => {
    const { root } = stubPage({});
    for (const theme of THEMES) {
      applyTheme(theme.id, root as unknown as HTMLElement);
      expect(root.getAttribute('data-theme')).toBe(theme.id);
      expect(root.classList.contains('light')).toBe(theme.base === 'light');
    }
  });

  it('the head script applies the same theme as applyTheme', () => {
    const cases: {
      stored?: Record<string, string>;
      search?: string;
      light?: boolean;
      want: string;
    }[] = [
      { want: 'graphite' },
      { stored: { 'ah.ui.theme': 'system' }, want: 'graphite' },
      { stored: { 'ah.ui.theme': 'dark' }, want: 'dark' },
      { light: true, want: 'light' },
      { stored: { 'ah.ui.theme': 'system' }, light: true, want: 'light' },
      { stored: { 'ah.ui.theme': 'solar-light' }, want: 'solar-light' },
      { stored: { 'ah.ui.theme': 'nocturne' }, light: true, want: 'nocturne' },
      { stored: { 'agent-harbor-theme': 'light' }, want: 'light' },
      { stored: { 'ah.ui.theme': 'fjord' }, search: '?theme=daylight', want: 'daylight' },
    ];
    for (const { want, ...page } of cases) {
      const { root } = stubPage(page);
      new Function(themeBootScript())();
      expect(root.getAttribute('data-theme'), JSON.stringify(page)).toBe(want);
      const base = THEMES.find(theme => theme.id === want)!.base;
      expect(root.classList.contains('light'), want).toBe(base === 'light');
      vi.unstubAllGlobals();
    }
  });
});

describe('ui.locale (specs/Localization.md § WebUI)', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('reads auto or a canonical BCP 47 tag, and anything else as auto', () => {
    expect(parseLocaleSetting(undefined)).toBe('auto');
    expect(parseLocaleSetting('AUTO')).toBe('auto');
    expect(parseLocaleSetting('pt-br')).toBe('pt-BR');
    expect(parseLocaleSetting(' zh-hans ')).toBe('zh-Hans');
    expect(parseLocaleSetting('en-XA')).toBe('en-XA');
    for (const bad of ['', 'en_US', 'de;', 'über', '<script>', 'x', 'en--US']) {
      expect(parseLocaleSetting(bad), bad).toBe('auto');
    }
    // The longest tag the account preference holds, and one past it (private
    // use: a variant may not repeat, and Intl refuses a tag that repeats one).
    const longest = `en-x${'-abcdefgh'.repeat(3)}-abc`;
    expect(longest).toHaveLength(35);
    expect(parseLocaleSetting(longest)).toBe(longest);
    expect(parseLocaleSetting(`${longest}d`)).toBe('auto');
  });

  it('keeps the device copy apart from the URL override, which pins the page', () => {
    const { storage } = stubPage({});
    expect(readLocaleSetting()).toBe('auto');
    expect(readSavedLocaleSetting()).toBeNull();
    expect(hasLocaleUrlOverride()).toBe(false);
    saveLocaleSetting('de');
    expect(storage.items.get('ah.ui.locale')).toBe('de');
    expect(readSavedLocaleSetting()).toBe('de');
    vi.stubGlobal('location', { search: '?locale=fr' });
    expect(readLocaleSetting()).toBe('fr');
    expect(readSavedLocaleSetting()).toBe('de');
    expect(hasLocaleUrlOverride()).toBe(true);
  });

  it('saves only a well-formed value', () => {
    const { storage } = stubPage({});
    saveLocaleSetting('de;');
    expect(storage.items.get('ah.ui.locale')).toBe('auto');
  });
});

describe('ui.sidebar.left / ui.sidebar.right (WUI-SH-10, TOP-66)', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('opens both sidebars by default', () => {
    stubPage({});
    expect(readSidebarSetting('left')).toBe(true);
    expect(readSidebarSetting('right')).toBe(true);
  });

  it('keeps each side choice apart, with the URL over the saved one', () => {
    const { storage } = stubPage({});
    saveSidebarSetting('left', false);
    expect(storage.items.get('ah.ui.sidebar.left')).toBe('closed');
    expect(readSidebarSetting('left')).toBe(false);
    expect(readSidebarSetting('right')).toBe(true);
    stubPage({ stored: { 'ah.ui.sidebar.left': 'closed' }, search: '?leftSidebar=1' });
    expect(readSidebarSetting('left')).toBe(true);
  });

  it('a preference signal starts from the saved choice and saves a toggle for the next page', () => {
    const { storage } = stubPage({ stored: { 'ah.ui.sidebar.right': 'closed' } });
    const [open, setOpen] = createSidebarPreference('right');
    expect(open()).toBe(false);
    setOpen(value => !value);
    expect(storage.items.get('ah.ui.sidebar.right')).toBe('open');
    // A page's own start (a story, a phone) is not saved.
    const [left] = createSidebarPreference('left', false);
    expect(left()).toBe(false);
    expect(storage.items.has('ah.ui.sidebar.left')).toBe(false);
  });
});
