/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `ui.theme` as an account preference (specs/Design-System/Themes.md THM-8):
 * the generic `ui.*` account sync (./account-preference-sync) for the theme,
 * whose account field is `theme` and whose values are `system` and the theme
 * ids of THM-1.
 */

import { isThemeId, type ThemeSetting } from '@agent-harbor/webui-shared/lib/themes';

import {
  AccountPreferenceUnavailable,
  createAccountPreferenceSync,
  createLiveAccountPreferenceService,
  type AccountPreferenceService,
  type AccountPreferenceState,
  type AccountPreferenceSync,
  type AccountPreferenceSyncOptions,
  type PreferenceDeviceStore,
  type UserPreferencesClient,
} from './account-preference-sync';

export { AccountPreferenceUnavailable as ThemePreferenceUnavailable };
export type { UserPreferencesClient };
export type ThemePreferenceService = AccountPreferenceService<ThemeSetting>;
export type AccountThemeState = AccountPreferenceState;
export type ThemeDeviceStore = PreferenceDeviceStore<ThemeSetting>;
export type ThemeAccountSync = AccountPreferenceSync<ThemeSetting>;
export type ThemeAccountSyncOptions = Omit<AccountPreferenceSyncOptions<ThemeSetting>, 'parse'>;

/** `system` or a theme id this release knows; anything else is `undefined`. */
export function knownThemeSetting(value: unknown): ThemeSetting | undefined {
  return value === 'system' || isThemeId(value) ? value : undefined;
}

export function createThemeAccountSync(options: ThemeAccountSyncOptions): ThemeAccountSync {
  return createAccountPreferenceSync({ ...options, parse: knownThemeSetting });
}

/** The live service: the `theme` field of `/api/v1/user/preferences`. */
export function createLiveThemePreferenceService(
  client: UserPreferencesClient,
): ThemePreferenceService {
  return createLiveAccountPreferenceService<ThemeSetting>(client, 'ui.theme');
}
