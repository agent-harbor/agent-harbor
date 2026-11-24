/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The colour theme (specs/Design-System/Themes.md).
 *
 * The user's choice is the personal UI setting `ui.theme`
 * (@agent-harbor/webui-shared/lib/ui-settings): a theme id or `system`, the
 * default, which follows `prefers-color-scheme` between Neon Cyan (dark) and
 * Figma Clean (light). The shown theme is the root's `data-theme` attribute,
 * plus the `light` class for a light-based theme (applyTheme).
 *
 * The document's head applies the saved choice before the first paint
 * (`themeBootScript`, entry-server.tsx), so there is no flash of the default;
 * this module keeps the choice in one signal for the hamburger menu's theme
 * list and the settings page, and `ThemeProvider` follows the OS while the
 * choice is `system`.
 */

import { createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  applyTheme,
  resolveTheme,
  type ThemeId,
  type ThemeSetting,
} from '@agent-harbor/webui-shared/lib/themes';
import { readThemeSetting, saveThemeSetting } from '@agent-harbor/webui-shared/lib/ui-settings';

const [setting, setSettingSignal] = createSignal<ThemeSetting>(readThemeSetting());
const [shown, setShown] = createSignal<ThemeId>(resolveTheme(setting()));

function show(next: ThemeSetting) {
  const id = resolveTheme(next);
  setShown(id);
  applyTheme(id);
}

/** Saves and shows the user's theme choice. */
function setThemeSetting(next: ThemeSetting) {
  setSettingSignal(next);
  saveThemeSetting(next);
  show(next);
}

interface ThemeState {
  /** The user's choice (`system` or a theme id). */
  setting: () => ThemeSetting;
  /** The theme on screen. */
  theme: () => ThemeId;
  setSetting: (setting: ThemeSetting) => void;
}

const STATE: ThemeState = { setting, theme: shown, setSetting: setThemeSetting };

/** Follows the OS's dark/light preference while the choice is `system`. */
export function ThemeProvider(props: { children: JSX.Element }) {
  onMount(() => {
    show(setting());
    const query = globalThis.matchMedia?.('(prefers-color-scheme: light)');
    if (!query) return;
    const onChange = () => {
      if (setting() === 'system') show('system');
    };
    query.addEventListener('change', onChange);
    onCleanup(() => query.removeEventListener('change', onChange));
  });
  return props.children;
}

/** The theme choice and the theme on screen; works with or without a ThemeProvider. */
export function useTheme(): ThemeState {
  return STATE;
}
