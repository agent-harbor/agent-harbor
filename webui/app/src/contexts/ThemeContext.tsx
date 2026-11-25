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
 * list, the settings page and the onboarding theme step, and `ThemeProvider`
 * follows the OS while the choice is `system`.
 *
 * The choice is also an account preference (Themes.md THM-8): given a
 * `ThemePreferenceService`, `ThemeProvider` starts the account sync
 * (lib/theme-account-sync): the account's value is taken on at start and when
 * the page is shown again, and every choice is written to the account.
 * Without one (Storybook, tests) the theme is local only.
 *
 * It also starts the motion setting (`ui.motion`, `ui.motionSpeed`;
 * @agent-harbor/webui-shared/lib/motion), which marks the same root, and,
 * given `motionPreferences`, its account sync (lib/motion-account-sync,
 * THM-8l) on the same terms as the theme's.
 */

import { createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  applyTheme,
  isThemeId,
  resolveTheme,
  THEME_ATTRIBUTE,
  type ThemeId,
  type ThemeSetting,
} from '@agent-harbor/webui-shared/lib/themes';
import { startMotion } from '@agent-harbor/webui-shared/lib/motion';
import {
  hasThemeUrlOverride,
  readSavedThemeSetting,
  readThemeSetting,
  readThemeSyncPending,
  saveThemeSetting,
  saveThemeSyncPending,
} from '@agent-harbor/webui-shared/lib/ui-settings';

import { startMotionAccountSync, type MotionPreferenceServices } from '../lib/motion-account-sync';
import {
  createThemeAccountSync,
  type AccountThemeState,
  type ThemeAccountSync,
  type ThemePreferenceService,
} from '../lib/theme-account-sync';

const [setting, setSettingSignal] = createSignal<ThemeSetting>(readThemeSetting());
/** The theme the root element names, if any (the boot script, a test, Storybook's toolbar). */
function rootTheme(): ThemeId | undefined {
  const id = globalThis.document?.documentElement.getAttribute(THEME_ATTRIBUTE);
  return isThemeId(id) ? id : undefined;
}

const [shown, setShown] = createSignal<ThemeId>(rootTheme() ?? resolveTheme(setting()));

// The theme on screen is the root's: follow it when something else sets it
// (Storybook's Theme toolbar marks the root directly), so the menus never
// show a choice other than the one on screen.
if (typeof MutationObserver !== 'undefined' && globalThis.document) {
  new MutationObserver(() => {
    const id = rootTheme();
    if (id && id !== shown()) setShown(id);
  }).observe(document.documentElement, { attributes: true, attributeFilter: [THEME_ATTRIBUTE] });
}

function show(next: ThemeSetting) {
  const id = resolveTheme(next);
  setShown(id);
  applyTheme(id);
}

const [accountState, setAccountState] = createSignal<AccountThemeState>('unavailable');
let accountSync: ThemeAccountSync | undefined;

/** Saves and shows the user's theme choice, and writes it to the account. */
function setThemeSetting(next: ThemeSetting) {
  setSettingSignal(next);
  saveThemeSetting(next);
  show(next);
  void accountSync?.choose(next);
}

/** Shows a choice the account gave (the device's copy is already saved). */
function adoptThemeSetting(next: ThemeSetting) {
  setSettingSignal(next);
  show(next);
}

/**
 * Starts keeping the theme in step with the account (THM-8) and reads it
 * once. A page pinned by `?theme=` does not sync (THM-8b, 1). Calling it again
 * replaces the service (a test, a story) and reads again.
 */
export function startThemeAccountSync(
  service: ThemePreferenceService,
): ThemeAccountSync | undefined {
  if (hasThemeUrlOverride()) return undefined;
  setAccountState('unknown');
  accountSync = createThemeAccountSync({
    service,
    device: {
      saved: readSavedThemeSetting,
      save: saveThemeSetting,
      pending: readThemeSyncPending,
      setPending: saveThemeSyncPending,
    },
    adopt: adoptThemeSetting,
    onAccountState: setAccountState,
  });
  void accountSync.sync();
  return accountSync;
}

/** Reads the account's theme again now (after a sign-in, THM-8b, 3). */
export function resyncAccountTheme(): Promise<AccountThemeState> {
  return accountSync ? accountSync.sync() : Promise.resolve(accountState());
}

/** Writes the current choice to the account (the onboarding step's Continue, THM-9c). */
function commitThemeSetting(): Promise<void> {
  return accountSync ? accountSync.choose(setting()) : Promise.resolve();
}

interface ThemeState {
  /** The user's choice (`system` or a theme id). */
  setting: () => ThemeSetting;
  /**
   * The choice a menu shows as selected: the setting, unless the theme on
   * screen is not the one it gives (a theme set from outside the setting),
   * then that theme, so the menus show the choice in effect.
   */
  selection: () => ThemeSetting;
  /** The theme on screen. */
  theme: () => ThemeId;
  setSetting: (setting: ThemeSetting) => void;
  /**
   * What the app knows of the account's theme (THM-8): `unavailable` when it
   * keeps none here (or there is no sync), `unknown` until the first answer.
   */
  account: () => AccountThemeState;
  /** Writes the current choice to the account, even the default (THM-9c). */
  commit: () => Promise<void>;
}

function selection(): ThemeSetting {
  const current = setting();
  return resolveTheme(current) === shown() ? current : shown();
}

const STATE: ThemeState = {
  setting,
  selection,
  theme: shown,
  setSetting: setThemeSetting,
  account: accountState,
  commit: commitThemeSetting,
};

/**
 * Follows the OS's dark/light preference while the choice is `system` (and
 * its reduced-motion preference while `ui.motion` is), and,
 * given `preferences`, keeps the choice in step with the account (THM-8c: at
 * start and when the page is shown again).
 */
export function ThemeProvider(props: {
  children: JSX.Element;
  preferences?: () => ThemePreferenceService | undefined;
  /** The account services of `ui.motion` and `ui.motionSpeed` (THM-8l); none: local only. */
  motionPreferences?: () => MotionPreferenceServices | undefined;
}) {
  onMount(() => {
    onCleanup(startMotion());
    const motionServices = props.motionPreferences?.();
    if (motionServices) {
      const motionSync = startMotionAccountSync(motionServices);
      const onVisible = () => {
        if (document.visibilityState === 'visible') void motionSync.refreshIfStale();
      };
      document.addEventListener('visibilitychange', onVisible);
      onCleanup(() => {
        document.removeEventListener('visibilitychange', onVisible);
        motionSync.stop();
      });
    }
    show(setting());
    const service = props.preferences?.();
    if (service && startThemeAccountSync(service)) {
      const onVisible = () => {
        if (document.visibilityState === 'visible') void accountSync?.refreshIfStale();
      };
      document.addEventListener('visibilitychange', onVisible);
      onCleanup(() => document.removeEventListener('visibilitychange', onVisible));
    }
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
