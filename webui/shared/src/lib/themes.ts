/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's colour themes (specs/Design-System/Themes.md). A theme is one
 * block of semantic tokens in webui/app/src/app.css, keyed by the root's
 * attribute:
 *
 *   <html data-theme="fjord">               a dark-based theme
 *   <html data-theme="daylight" class="light">  a light-based theme
 *
 * `dark` (Neon Cyan) is the `:root` block itself and `light` (Figma Clean)
 * the `:root.light` block. Every other theme overrides every token of its
 * base on top of it; a light-based theme also carries the `light` class, so
 * what keys on `.light` (color-scheme, the activity feed's light hues)
 * follows it. Code colours, the modal backdrop and the feedback kit read the
 * theme's tokens, not `.light`.
 *
 * The user's choice is a `ThemeSetting`: a theme id, or `system` (the
 * default), which follows `prefers-color-scheme` between Graphite
 * (`SYSTEM_DARK_THEME`) and Figma Clean (`SYSTEM_LIGHT_THEME`), Themes.md
 * THM-5a.
 */

export type ThemeBase = 'dark' | 'light';

export interface ThemeInfo {
  /** The `data-theme` value and the setting's value. */
  readonly id: string;
  /** The name a menu shows. */
  readonly name: string;
  /** Which of the two built-in themes it overrides (and whether `.light` is set). */
  readonly base: ThemeBase;
  /** The editor colour scheme it is modelled on, if any. */
  readonly inspiredBy?: string;
}

/** Every theme, in the order the menus list them. */
export const THEMES = [
  { id: 'dark', name: 'Neon Cyan', base: 'dark' },
  { id: 'light', name: 'Figma Clean', base: 'light' },
  { id: 'nocturne', name: 'Nocturne', base: 'dark', inspiredBy: 'Dracula' },
  { id: 'fjord', name: 'Fjord', base: 'dark', inspiredBy: 'Nord' },
  { id: 'onyx', name: 'Onyx', base: 'dark', inspiredBy: 'One Dark' },
  { id: 'graphite', name: 'Graphite', base: 'dark', inspiredBy: 'Dark Modern' },
  { id: 'charcoal', name: 'Charcoal', base: 'dark', inspiredBy: 'New UI Dark' },
  { id: 'dusk', name: 'Dusk', base: 'dark', inspiredBy: 'Dark Dimmed' },
  { id: 'solar-dark', name: 'Solar Dark', base: 'dark', inspiredBy: 'Solarized Dark' },
  { id: 'solar-light', name: 'Solar Light', base: 'light', inspiredBy: 'Solarized Light' },
  { id: 'daylight', name: 'Daylight', base: 'light', inspiredBy: 'GitHub Light' },
] as const satisfies readonly ThemeInfo[];

export type ThemeId = (typeof THEMES)[number]['id'];

/** The user's choice: a theme, or `system` (dark or light as the OS prefers). */
export type ThemeSetting = ThemeId | 'system';

/**
 * What `system` (and so the default, before a choice) shows when the OS
 * prefers dark: Graphite (operator, 2026-11-25; Themes.md THM-5a).
 */
export const SYSTEM_DARK_THEME: ThemeId = 'graphite';

/** What `system` shows when the OS prefers light: Figma Clean. */
export const SYSTEM_LIGHT_THEME: ThemeId = 'light';

export const DEFAULT_THEME_SETTING: ThemeSetting = 'system';

/** The label of the `system` choice. */
export const SYSTEM_THEME_LABEL = 'System (dark/light)';

export const THEME_IDS: readonly ThemeId[] = THEMES.map(theme => theme.id);

/** The root attribute that names the theme. */
export const THEME_ATTRIBUTE = 'data-theme';

export function isThemeId(value: unknown): value is ThemeId {
  return typeof value === 'string' && (THEME_IDS as readonly string[]).includes(value);
}

export function parseThemeSetting(value: string | null | undefined): ThemeSetting {
  return value === 'system' || isThemeId(value) ? value : DEFAULT_THEME_SETTING;
}

export function themeInfo(id: ThemeId): ThemeInfo {
  return THEMES.find(theme => theme.id === id)!;
}

/** A menu's label: "Fjord (Nord-inspired)", "Neon Cyan". */
export function themeLabel(theme: ThemeInfo): string {
  return theme.inspiredBy ? `${theme.name} (${theme.inspiredBy}-inspired)` : theme.name;
}

function prefersLight(): boolean {
  try {
    return globalThis.matchMedia?.('(prefers-color-scheme: light)').matches ?? false;
  } catch {
    return false;
  }
}

/**
 * The theme a setting shows: `system` is {@link SYSTEM_LIGHT_THEME} when the OS
 * prefers light, else {@link SYSTEM_DARK_THEME}.
 */
export function resolveTheme(setting: ThemeSetting, osPrefersLight = prefersLight()): ThemeId {
  if (setting !== 'system') return setting;
  return osPrefersLight ? SYSTEM_LIGHT_THEME : SYSTEM_DARK_THEME;
}

/** Marks the root element with the theme: `data-theme`, and `light` for a light-based one. */
export function applyTheme(
  id: ThemeId,
  root: HTMLElement | undefined = globalThis.document?.documentElement,
): void {
  if (!root) return;
  root.setAttribute(THEME_ATTRIBUTE, id);
  root.classList.toggle('light', themeInfo(id).base === 'light');
}
