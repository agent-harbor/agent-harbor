/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's user settings that the browser keeps: the user layer of
 * `ui.activity.verbosity` (specs/Activity-Feed-Presentation.md, AFP-AREQ4) and
 * `ui.timeline.scrub` (specs/WebUI-Task-Details-Page.md, TDP-AREQ7) and
 * `ui.theme` (specs/Design-System/Themes.md), `ui.motion` and
 * `ui.motionSpeed` (specs/Design-System/Design-System.md, "Motion"), and
 * `ui.sidebar.left` / `ui.sidebar.right`, whether the user keeps each sidebar
 * open on every page (specs/Design-System/WebUI-Design-Brief.md,
 * WUI-SH-10/WUI-SH-11). The URL is the environment layer: `?verbosity=2`,
 * `?scrub=hover`, `?theme=fjord`, `?motion=off` or `?motionSpeed=fast`
 * overrides the saved value for that page. A missing or unreadable store
 * gives the default.
 */

import { DEFAULT_VERBOSITY, parseVerbosity, type Verbosity } from './activity-presentation.js';
import {
  MOTION_ATTRIBUTE,
  MOTION_SCALE_PROPERTY,
  MOTION_SPEEDS,
  parseMotionSetting,
  parseMotionSpeed,
  REDUCED_MOTION_QUERY,
  type MotionSetting,
  type MotionSpeed,
} from './motion-setting.js';
import { parseThemeSetting, THEME_ATTRIBUTE, THEMES, type ThemeSetting } from './themes.js';

export type ScrubMode = 'click' | 'hover';

const KEYS = {
  'ui.activity.verbosity': 'ah.ui.activity.verbosity',
  'ui.timeline.scrub': 'ah.ui.timeline.scrub',
  'ui.theme': 'ah.ui.theme',
  'ui.motion': 'ah.ui.motion',
  'ui.motionSpeed': 'ah.ui.motionSpeed',
  'ui.sidebar.left': 'ah.ui.sidebar.left',
  'ui.sidebar.right': 'ah.ui.sidebar.right',
} as const;

/** Where the theme was kept before it became `ui.theme` (dark or light only). */
const LEGACY_THEME_KEY = 'agent-harbor-theme';

const URL_PARAMS = {
  'ui.activity.verbosity': 'verbosity',
  'ui.timeline.scrub': 'scrub',
  'ui.theme': 'theme',
  'ui.motion': 'motion',
  'ui.motionSpeed': 'motionSpeed',
  'ui.sidebar.left': 'leftSidebar',
  'ui.sidebar.right': 'rightSidebar',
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

/** A page's sidebar: the left one (the workspace tree) or the right one (its side panel). */
export type SidebarSide = 'left' | 'right';

/**
 * `ui.sidebar.left` / `ui.sidebar.right`: whether the user keeps that sidebar
 * open, on every page (`?leftSidebar=0` / `?rightSidebar=0` override it). Open by default
 * (WUI-SH-10).
 */
export function readSidebarSetting(side: SidebarSide): boolean {
  const name = side === 'left' ? 'ui.sidebar.left' : 'ui.sidebar.right';
  const value = fromUrl(name) ?? stored(name);
  return !(value === '0' || value === 'false' || value === 'closed');
}

/** Saves the user's open or closed choice for that sidebar. */
export function saveSidebarSetting(side: SidebarSide, open: boolean): void {
  save(side === 'left' ? 'ui.sidebar.left' : 'ui.sidebar.right', open ? 'open' : 'closed');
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

/** `ui.motion`: `system` (the default: off when the OS asks for reduced motion), `on` or `off`. */
export function readMotionSetting(): MotionSetting {
  return parseMotionSetting(fromUrl('ui.motion') ?? stored('ui.motion'));
}

/** Saves the user's `ui.motion`. */
export function saveMotionSetting(setting: MotionSetting): void {
  save('ui.motion', setting);
}

/** `ui.motionSpeed`: `slow`, `normal` (the default) or `fast`. */
export function readMotionSpeedSetting(): MotionSpeed {
  return parseMotionSpeed(fromUrl('ui.motionSpeed') ?? stored('ui.motionSpeed'));
}

/** Saves the user's `ui.motionSpeed`. */
export function saveMotionSpeedSetting(speed: MotionSpeed): void {
  save('ui.motionSpeed', speed);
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

/**
 * The same as `applyMotion(resolveMotion(readMotionSetting()),
 * readMotionSpeedSetting())`, as a classic inline script for the document's
 * <head> (entry-server.tsx): nothing animates before the saved choice holds.
 */
export function motionBootScript(): string {
  const factors = JSON.stringify(Object.fromEntries(MOTION_SPEEDS.map(s => [s.id, s.factor])));
  const param = (name: SettingName) => JSON.stringify(URL_PARAMS[name]);
  const key = (name: SettingName) => JSON.stringify(KEYS[name]);
  return (
    `(function(){try{var f=${factors},q=null,m=null,v=null;` +
    `try{q=new URLSearchParams(location.search);m=q.get(${param('ui.motion')});v=q.get(${param('ui.motionSpeed')});}catch(e){}` +
    `try{m=m||localStorage.getItem(${key('ui.motion')});v=v||localStorage.getItem(${key('ui.motionSpeed')});}catch(e){}` +
    `if(m!=='on'&&m!=='off')m=window.matchMedia&&matchMedia(${JSON.stringify(REDUCED_MOTION_QUERY)}).matches?'off':'on';` +
    `var r=document.documentElement;r.setAttribute(${JSON.stringify(MOTION_ATTRIBUTE)},m);` +
    `r.style.setProperty(${JSON.stringify(MOTION_SCALE_PROPERTY)},String(f.hasOwnProperty(v)?f[v]:1));` +
    `}catch(e){}})();`
  );
}
