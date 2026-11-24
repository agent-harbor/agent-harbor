/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's user settings that the browser keeps: the user layer of
 * `ui.activity.verbosity` (specs/Activity-Feed-Presentation.md, AFP-AREQ4) and
 * `ui.timeline.scrub` (specs/WebUI-Task-Details-Page.md, TDP-AREQ7) and
 * `ui.theme` (specs/Design-System/Themes.md). The URL is the environment
 * layer: `?verbosity=2`, `?scrub=hover` or `?theme=fjord` overrides the saved
 * value for that page. A missing or unreadable store gives the default.
 */

import { DEFAULT_VERBOSITY, parseVerbosity, type Verbosity } from './activity-presentation.js';
import { parseThemeSetting, THEME_ATTRIBUTE, THEMES, type ThemeSetting } from './themes.js';

export type ScrubMode = 'click' | 'hover';

const KEYS = {
  'ui.activity.verbosity': 'ah.ui.activity.verbosity',
  'ui.timeline.scrub': 'ah.ui.timeline.scrub',
  'ui.theme': 'ah.ui.theme',
} as const;

/** Where the theme was kept before it became `ui.theme` (dark or light only). */
const LEGACY_THEME_KEY = 'agent-harbor-theme';

const URL_PARAMS = {
  'ui.activity.verbosity': 'verbosity',
  'ui.timeline.scrub': 'scrub',
  'ui.theme': 'theme',
} as const;

type SettingName = keyof typeof KEYS;

function stored(name: SettingName): string | null {
  try {
    return globalThis.localStorage?.getItem(KEYS[name]) ?? null;
  } catch {
    return null;
  }
}

function fromUrl(name: SettingName): string | null {
  try {
    const search = globalThis.location?.search;
    return search ? new URLSearchParams(search).get(URL_PARAMS[name]) : null;
  } catch {
    return null;
  }
}

function save(name: SettingName, value: string): void {
  try {
    globalThis.localStorage?.setItem(KEYS[name], value);
  } catch {
    /* a private window: the change holds for this page only */
  }
}

/** `ui.activity.verbosity`: the URL's, else the saved, else the default (1). */
export function readVerbositySetting(): Verbosity {
  const value = fromUrl('ui.activity.verbosity') ?? stored('ui.activity.verbosity');
  return value === null ? DEFAULT_VERBOSITY : parseVerbosity(value);
}

/** Saves the level as the user's `ui.activity.verbosity`. */
export function saveVerbositySetting(level: Verbosity): void {
  save('ui.activity.verbosity', String(level));
}

/** `ui.timeline.scrub`: `click` (the default) or `hover`. */
export function readScrubSetting(): ScrubMode {
  const value = fromUrl('ui.timeline.scrub') ?? stored('ui.timeline.scrub');
  return value === 'hover' ? 'hover' : 'click';
}

/** Saves the user's `ui.timeline.scrub`. */
export function saveScrubSetting(mode: ScrubMode): void {
  save('ui.timeline.scrub', mode);
}

function legacyTheme(): string | null {
  try {
    return globalThis.localStorage?.getItem(LEGACY_THEME_KEY) ?? null;
  } catch {
    return null;
  }
}

/** `ui.theme`: a theme id or `system` (the default: dark or light as the OS prefers). */
export function readThemeSetting(): ThemeSetting {
  return parseThemeSetting(fromUrl('ui.theme') ?? stored('ui.theme') ?? legacyTheme());
}

/** Saves the user's `ui.theme`. */
export function saveThemeSetting(setting: ThemeSetting): void {
  save('ui.theme', setting);
}

/**
 * The same as `applyTheme(resolveTheme(readThemeSetting()))`, as a classic
 * inline script for the document's <head> (entry-server.tsx): it runs before
 * the first paint, so a saved theme never flashes the default first.
 */
export function themeBootScript(): string {
  const ids = JSON.stringify(THEMES.map(theme => theme.id));
  const light = JSON.stringify(THEMES.filter(theme => theme.base === 'light').map(t => t.id));
  return (
    `(function(){try{var ids=${ids},light=${light},s=null;` +
    `try{s=new URLSearchParams(location.search).get(${JSON.stringify(URL_PARAMS['ui.theme'])});}catch(e){}` +
    `try{s=s||localStorage.getItem(${JSON.stringify(KEYS['ui.theme'])})||localStorage.getItem(${JSON.stringify(LEGACY_THEME_KEY)});}catch(e){}` +
    `var t=ids.indexOf(s)>=0?s:(window.matchMedia&&matchMedia('(prefers-color-scheme: light)').matches?'light':'dark');` +
    `var r=document.documentElement;r.setAttribute(${JSON.stringify(THEME_ATTRIBUTE)},t);` +
    `if(light.indexOf(t)>=0)r.classList.add('light');else r.classList.remove('light');` +
    `}catch(e){}})();`
  );
}
