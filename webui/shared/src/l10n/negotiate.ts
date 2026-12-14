// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Locale negotiation for the WebUI and Electron (specs/Localization.md
 * § Locale negotiation and fallback): the account preference first, then the
 * browser's languages, matched against the locales present with
 * `@fluent/langneg`'s filtering strategy. No match means `en`.
 *
 * `@fluent/langneg` adds likely subtags from a small table of its own, without
 * which its last step, a language-only range, matches `zh-TW` (Traditional) to
 * `zh-Hans` (Simplified). A match therefore counts only when it and the request
 * have the same likely script, from `Intl.Locale#maximize` (CLDR's full table);
 * `zh-TW` and `zh-HK` then match nothing, as the spec requires.
 */

import { negotiateLanguages } from '@fluent/langneg';

/** The source locale every build carries. */
export const SOURCE_LOCALE = 'en';

function isAuto(value: string | null | undefined): boolean {
  return !value || value.trim() === '' || value.trim().toLowerCase() === 'auto';
}

/** The requested list: the account preference unless unset or `auto`, else the browser's. */
export function requestedLocales(
  preference: string | null | undefined,
  browser: readonly string[],
): string[] {
  if (!isAuto(preference)) return [preference!.trim()];
  return browser.filter(tag => tag.trim() !== '');
}

function likelyScript(tag: string): string | undefined {
  try {
    return new Intl.Locale(tag).maximize().script;
  } catch {
    return undefined;
  }
}

/** The fallback chain for `requested` over `available`, ending in `en`. */
export function negotiate(requested: readonly string[], available: readonly string[]): string[] {
  const chain: string[] = [];
  for (const request of requested) {
    const script = likelyScript(request);
    if (script === undefined && likelyScript(request.split('-')[0] ?? request) === undefined)
      continue;
    const matched = negotiateLanguages([request], [...available], { strategy: 'filtering' });
    for (const tag of matched) {
      if (likelyScript(tag) === script && !chain.includes(tag)) chain.push(tag);
    }
  }
  return [...chain.filter(tag => tag !== SOURCE_LOCALE), SOURCE_LOCALE];
}
