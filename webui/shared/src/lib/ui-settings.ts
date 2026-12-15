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
 * gives the default. `ui.theme` is also an account preference (Themes.md
 * THM-8): this store is the device's copy, which
 * webui/app/src/lib/theme-account-sync.ts keeps in step with the account.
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
import {
  parseThemeSetting,
  SYSTEM_DARK_THEME,
  SYSTEM_LIGHT_THEME,
  THEME_ATTRIBUTE,
  THEMES,
  type ThemeSetting,
} from './themes.js';

export type ScrubMode = 'click' | 'hover';

const KEYS = {
  'ui.activity.verbosity': 'ah.ui.activity.verbosity',
  'ui.timeline.scrub': 'ah.ui.timeline.scrub',
  'ui.theme': 'ah.ui.theme',
  'ui.motion': 'ah.ui.motion',
  'ui.motionSpeed': 'ah.ui.motionSpeed',
  'ui.sidebar.left': 'ah.ui.sidebar.left',
  'ui.sidebar.right': 'ah.ui.sidebar.right',
  'ui.fleet.cpuView': 'ah.ui.fleet.cpuView',
  'ui.locale': 'ah.ui.locale',
} as const;

/**
 * The key marking a `ui.*` account preference (`ui.theme`, `ui.motion`) whose
 * device copy the account has not received yet (specs/Design-System/Themes.md
 * THM-8d, THM-8l): `ah.ui.theme.pending`. The next sync sends it first.
 */
function pendingKey(name: string): string {
  return `ah.${name}.pending`;
}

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
  'ui.fleet.cpuView': 'cpuView',
  'ui.locale': 'locale',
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

/**
 * `ui.fleet.cpuView`: the fleet dialog's CPU indicator shows the fleet over
 * time (`series`, the default) or each machine now (`machines`)
 * (specs/Fleet-Balance/Fleet-Summary.md § The dialog → Indicators).
 */
export type FleetCpuView = 'series' | 'machines';

export function readFleetCpuViewSetting(): FleetCpuView {
  const value = fromUrl('ui.fleet.cpuView') ?? stored('ui.fleet.cpuView');
  return value === 'machines' ? 'machines' : 'series';
}

/** Saves the user's `ui.fleet.cpuView`. */
export function saveFleetCpuViewSetting(view: FleetCpuView): void {
  save('ui.fleet.cpuView', view);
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

/** `ui.theme`: a theme id or `system` (the default: Graphite or Figma Clean as the OS prefers). */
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

/** The device's own saved `ui.motion`, without the URL's override: `null` if never saved (THM-8l). */
export function readSavedMotionSetting(): MotionSetting | null {
  const value = stored('ui.motion');
  return value === null ? null : parseMotionSetting(value);
}

/** The device's own saved `ui.motionSpeed`, without the URL's override: `null` if never saved. */
export function readSavedMotionSpeedSetting(): MotionSpeed | null {
  const value = stored('ui.motionSpeed');
  return value === null ? null : parseMotionSpeed(value);
}

/** Whether `?motion=` / `?motionSpeed=` pins that setting on this page (it does not sync, THM-8b 1). */
export function hasMotionUrlOverride(name: 'ui.motion' | 'ui.motionSpeed'): boolean {
  return fromUrl(name) !== null;
}

/**
 * The device's own saved `ui.theme`, without the URL's override or the
 * legacy key: `null` when this device never saved a choice (THM-8e).
 */
export function readSavedThemeSetting(): ThemeSetting | null {
  const value = stored('ui.theme');
  return value === null ? null : parseThemeSetting(value);
}

/** Whether `?theme=` pins this page's theme (THM-8b, 1: the page does not sync). */
export function hasThemeUrlOverride(): boolean {
  return fromUrl('ui.theme') !== null;
}

/**
 * `ui.locale`, the interface language (specs/Localization.md § WebUI):
 * `auto` (follow the browser's languages) or a BCP 47 tag in canonical form
 * (`pt-br` reads as `pt-BR`). Anything else reads as `auto`, as does a tag
 * longer than the 35 characters the account preference holds.
 */
export function parseLocaleSetting(value: string | null | undefined): string {
  const trimmed = value?.trim() ?? '';
  if (trimmed === '' || trimmed.toLowerCase() === 'auto' || trimmed.length > 35) return 'auto';
  try {
    const canonical = Intl.getCanonicalLocales(trimmed)[0];
    return canonical !== undefined && canonical.length <= 35 ? canonical : 'auto';
  } catch {
    return 'auto';
  }
}

/** `ui.locale`: the URL's `?locale=`, else the device's, else `auto`. */
export function readLocaleSetting(): string {
  return parseLocaleSetting(fromUrl('ui.locale') ?? stored('ui.locale'));
}

/** The device's own saved `ui.locale`, without the URL's override: `null` if never saved. */
export function readSavedLocaleSetting(): string | null {
  const value = stored('ui.locale');
  return value === null ? null : parseLocaleSetting(value);
}

/** Saves the user's `ui.locale` on this device. */
export function saveLocaleSetting(setting: string): void {
  save('ui.locale', parseLocaleSetting(setting));
}

/** Whether `?locale=` pins this page's language (it does not sync, as THM-8b 1 for the theme). */
export function hasLocaleUrlOverride(): boolean {
  return fromUrl('ui.locale') !== null;
}

/** Whether the device's value of the `ui.*` preference `name` still has to reach the account (THM-8d). */
export function readUiSyncPending(name: string): boolean {
  try {
    return globalThis.localStorage?.getItem(pendingKey(name)) === '1';
  } catch {
    return false;
  }
}

/** Marks (or clears) the device's value of `name` as not yet received by the account. */
export function saveUiSyncPending(name: string, pending: boolean): void {
  try {
    if (pending) globalThis.localStorage?.setItem(pendingKey(name), '1');
    else globalThis.localStorage?.removeItem(pendingKey(name));
  } catch {
    /* a private window: the next load reads the account again */
  }
}

/** `readUiSyncPending('ui.theme')`. */
export function readThemeSyncPending(): boolean {
  return readUiSyncPending('ui.theme');
}

/** `saveUiSyncPending('ui.theme', pending)`. */
export function saveThemeSyncPending(pending: boolean): void {
  saveUiSyncPending('ui.theme', pending);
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
    `var t=ids.indexOf(s)>=0?s:(window.matchMedia&&matchMedia('(prefers-color-scheme: light)').matches?${JSON.stringify(SYSTEM_LIGHT_THEME)}:${JSON.stringify(SYSTEM_DARK_THEME)});` +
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
