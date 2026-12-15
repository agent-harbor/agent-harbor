// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The interface language in the browser (specs/Localization.md § WebUI): the
 * `ui.locale` setting (`auto` or a BCP 47 tag), applied with setLocale and
 * copied into the `ah-locale` cookie, which server rendering reads so the
 * next page renders in the same language. Its account sync is
 * lib/locale-account-sync.
 */

import { createSignal } from 'solid-js';

import {
  LOCALE_COOKIE,
  PSEUDO_LOCALES,
  requestedLocales,
  setLocale,
  SOURCE_LOCALE,
} from '@agent-harbor/webui-shared/l10n';
import {
  hasLocaleUrlOverride,
  parseLocaleSetting,
  readLocaleSetting,
  readSavedLocaleSetting,
  saveLocaleSetting,
} from '@agent-harbor/webui-shared/lib/ui-settings';

import { appCatalogs, catalogReviews } from './l10n-catalogs';

/** Pseudo-locales are offered in development builds and tests only (§ Pseudo-locales). */
const OFFER_PSEUDO = import.meta.env.DEV;

/**
 * Where a machine-translated ("beta") language's picker note sends feedback:
 * the product's issue tracker, which the desktop app's "Report issue" opens
 * too (electron-app/src/main/external-links.ts REPORT_ISSUE_URL).
 */
export const TRANSLATION_FEEDBACK_URL = 'https://github.com/agent-harbor/agent-harbor/issues';

/** The cookie lives a year: it only mirrors the device's saved choice. */
const COOKIE_MAX_AGE_SECONDS = 365 * 24 * 60 * 60;

const [setting, setSettingSignal] = createSignal('auto');

/** The `ui.locale` in effect on this page: `auto` or a tag. */
export const localeSetting = setting;

/** A language the picker offers; `beta` when its translation is machine-only. */
export interface OfferedLocale {
  tag: string;
  beta: boolean;
}

/**
 * The languages the picker offers: English, each locale the build has a
 * catalog for, and in development the pseudo-locales.
 */
export function offeredLocales(): OfferedLocale[] {
  const translated = Object.keys(appCatalogs)
    .filter(tag => tag !== SOURCE_LOCALE)
    .sort()
    .map(tag => ({ tag, beta: catalogReviews[tag] !== 'native' }));
  const pseudo = OFFER_PSEUDO ? PSEUDO_LOCALES.map(tag => ({ tag, beta: false })) : [];
  return [{ tag: SOURCE_LOCALE, beta: false }, ...translated, ...pseudo];
}

/**
 * `tag`'s name in its own language (`Deutsch` for `de`), as the picker shows
 * it, else the tag itself (an engine without that name).
 */
export function nativeLanguageName(tag: string): string {
  try {
    const name = new Intl.DisplayNames([tag], { type: 'language' }).of(tag);
    return name && name !== tag ? name : tag;
  } catch {
    return tag;
  }
}

/** Writes the `ah-locale` cookie the server renders with (request.ts cookieLocale). */
function writeLocaleCookie(value: string): void {
  if (typeof document === 'undefined') return;
  const secure = globalThis.location?.protocol === 'https:' ? '; Secure' : '';
  document.cookie = `${LOCALE_COOKIE}=${encodeURIComponent(value)}; Path=/; Max-Age=${COOKIE_MAX_AGE_SECONDS}; SameSite=Lax${secure}`;
}

/**
 * Saves `value` as the device's `ui.locale` and its cookie: what both the
 * user's choice and the account sync's device copy write.
 */
export function saveDeviceLocale(value: string): void {
  const parsed = parseLocaleSetting(value);
  saveLocaleSetting(parsed);
  writeLocaleCookie(parsed);
}

function show(value: string): void {
  setSettingSignal(value);
  const browser = typeof navigator === 'undefined' ? [] : (navigator.languages ?? []);
  setLocale(requestedLocales(value, browser), appCatalogs, OFFER_PSEUDO);
}

const choiceListeners = new Set<(value: string) => void>();

/**
 * Calls `listener` with every language the user chooses (not one the account
 * gave): the account sync writes it to the account. Returns the unsubscribe
 * function.
 */
export function onLocaleChoice(listener: (value: string) => void): () => void {
  choiceListeners.add(listener);
  return () => choiceListeners.delete(listener);
}

/**
 * Applies the user's choice of language: saved with its cookie, unless the
 * URL pins this page (`?locale=`), and sent to the account. With
 * `fromAccount` it only shows the account's value, whose device copy the
 * sync saved.
 */
export function setLocaleSetting(next: string, options: { fromAccount?: boolean } = {}): void {
  const value = parseLocaleSetting(next);
  show(value);
  if (options.fromAccount || hasLocaleUrlOverride()) return;
  saveDeviceLocale(value);
  for (const listener of choiceListeners) listener(value);
}

/**
 * Applies the saved language after hydration (the client entry hydrates in
 * the language the server rendered), and renews the cookie from the
 * device's copy, so the next server render agrees with it.
 */
export function startInterfaceLanguage(): void {
  const saved = readSavedLocaleSetting();
  if (saved !== null) writeLocaleCookie(saved);
  show(readLocaleSetting());
}
