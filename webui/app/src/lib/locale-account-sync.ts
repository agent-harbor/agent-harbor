// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The interface language as an account preference (specs/Localization.md
 * § WebUI; the REST `locale` field, specs/REST-Service/API.md § User
 * Preferences), synced as the theme and motion are (Themes.md THM-8): the
 * device's copy shows at once, the account's wins once read, and a choice
 * made offline reaches the account on the next sync. A page pinned by
 * `?locale=` does not sync, and a pseudo-locale never reaches the account: it
 * is offered in development builds only, and a release build would list it
 * (specs/Localization.md § Pseudo-locales).
 */

import { PSEUDO_LOCALES } from '@agent-harbor/webui-shared/l10n';
import {
  hasLocaleUrlOverride,
  parseLocaleSetting,
  readSavedLocaleSetting,
  readUiSyncPending,
  saveUiSyncPending,
} from '@agent-harbor/webui-shared/lib/ui-settings';

import {
  createAccountPreferenceSync,
  createLiveAccountPreferenceService,
  type AccountPreferenceService,
  type AccountPreferenceSync,
  type AccountPreferenceSyncOptions,
  type UserPreferencesClient,
} from './account-preference-sync';
import {
  onLocaleChoice,
  saveDeviceLocale,
  setLocaleSetting,
  startInterfaceLanguage,
} from './interface-language';

/**
 * The account's value as a setting: `auto` or a canonical tag. A value this
 * client cannot read (not a string, or not a tag) is ignored, not adopted as
 * `auto`, so it never overwrites the device's choice.
 */
export function knownLocaleSetting(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  const parsed = parseLocaleSetting(value);
  if (isPseudoLocale(parsed)) return undefined;
  return parsed === 'auto' && value.trim().toLowerCase() !== 'auto' ? undefined : parsed;
}

function isPseudoLocale(value: string | null): boolean {
  return value !== null && (PSEUDO_LOCALES as readonly string[]).includes(value);
}

/**
 * The device's copy as the sync sees it: a pseudo-locale counts as no choice,
 * so it never seeds the account.
 */
function savedForAccount(): string | null {
  const saved = readSavedLocaleSetting();
  return isPseudoLocale(saved) ? null : saved;
}

/** The live service of `ui.locale` over the REST client. */
export function createLiveLocalePreferenceService(
  client: UserPreferencesClient,
): AccountPreferenceService<string> {
  return createLiveAccountPreferenceService<string>(client, 'ui.locale');
}

type Tuning = Pick<AccountPreferenceSyncOptions<string>, 'timeoutMs' | 'refreshAfterMs' | 'now'>;

export interface LocaleAccountSync {
  /** The sync, unless the URL pins the page's language. */
  sync: AccountPreferenceSync<string> | undefined;
  /** Stops writing the user's choices to the account. */
  stop(): void;
}

/** Starts the sync of `ui.locale` with the account. */
export function startLocaleAccountSync(
  service: AccountPreferenceService<string>,
  tuning: Tuning = {},
): LocaleAccountSync {
  if (hasLocaleUrlOverride()) return { sync: undefined, stop: () => {} };
  const sync = createAccountPreferenceSync<string>({
    ...tuning,
    service,
    // While this device shows a pseudo-locale, the account's language is not
    // adopted (the sync treats it as unreadable and leaves it alone), so a
    // load or refocus does not undo the pseudo-locale.
    parse: raw => (isPseudoLocale(readSavedLocaleSetting()) ? undefined : knownLocaleSetting(raw)),
    device: {
      saved: savedForAccount,
      save: saveDeviceLocale,
      pending: () => readUiSyncPending('ui.locale'),
      setPending: pending => saveUiSyncPending('ui.locale', pending),
    },
    adopt: value => setLocaleSetting(value, { fromAccount: true }),
  });
  const unsubscribe = onLocaleChoice(value => {
    if (!isPseudoLocale(value)) void sync.choose(value);
  });
  void sync.sync();
  return { sync, stop: unsubscribe };
}

/**
 * Applies the saved language (lib/interface-language, after hydration),
 * starts its account sync and reads the account again when the page is
 * shown after a while (THM-8c). Returns the function that stops the sync.
 */
export function startLocaleWithAccount(service: AccountPreferenceService<string>): () => void {
  startInterfaceLanguage();
  const { sync, stop } = startLocaleAccountSync(service);
  if (!sync || typeof document === 'undefined') return stop;
  const onVisible = () => {
    if (document.visibilityState === 'visible') void sync.refreshIfStale();
  };
  document.addEventListener('visibilitychange', onVisible);
  return () => {
    document.removeEventListener('visibilitychange', onVisible);
    stop();
  };
}
