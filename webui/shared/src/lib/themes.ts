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

import { format, t } from '../l10n';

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

/**
 * Every theme, in the order the menus list them. `name` is a getter, so it
 * reads in the current locale whenever it is read; `inspiredBy` names another
 * product's colour scheme and stays as it is.
 */
export const THEMES = [
  {
    id: 'dark',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Neon Cyan`);
    },
    base: 'dark',
  },
  {
    id: 'light',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Figma Clean`);
    },
    base: 'light',
  },
  {
    id: 'nocturne',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Nocturne`);
    },
    base: 'dark',
    inspiredBy: 'Dracula',
  },
  {
    id: 'fjord',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Fjord`);
    },
    base: 'dark',
    inspiredBy: 'Nord',
  },
  {
    id: 'onyx',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Onyx`);
    },
    base: 'dark',
    inspiredBy: 'One Dark',
  },
  {
    id: 'graphite',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Graphite`);
    },
    base: 'dark',
    inspiredBy: 'Dark Modern',
  },
  {
    id: 'charcoal',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Charcoal`);
    },
    base: 'dark',
    inspiredBy: 'New UI Dark',
  },
  {
    id: 'dusk',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Dusk`);
    },
    base: 'dark',
    inspiredBy: 'Dark Dimmed',
  },
  {
    id: 'solar-dark',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Solar Dark`);
    },
    base: 'dark',
    inspiredBy: 'Solarized Dark',
  },
  {
    id: 'solar-light',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Solar Light`);
    },
    base: 'light',
    inspiredBy: 'Solarized Light',
  },
  {
    id: 'daylight',
    get name() {
      return format(t({ ctx: 'colour theme name' })`Daylight`);
    },
    base: 'light',
    inspiredBy: 'Primer',
  },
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

/** The label of the `system` choice, in the current locale. */
export function systemThemeLabel(): string {
  return format(t`System (dark/light)`);
}

/**
 * The English label of the `system` choice.
 *
 * @deprecated A constant cannot follow the locale: call {@link systemThemeLabel}
 * at render time instead.
 */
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
  const name = theme.name;
  const inspiredBy = theme.inspiredBy;
  if (!inspiredBy) return name;
  return format(
    t({
      comment:
        'name: a colour theme name; inspiredBy: the editor colour scheme it is modelled on (Nord, Dracula)',
    })`${name} (${inspiredBy}-inspired)`,
  );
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
