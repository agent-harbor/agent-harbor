// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The locale of one server-rendered request (specs/Localization.md § WebUI,
 * "Server rendering"): the locale cookie, which carries the account
 * preference, else `Accept-Language` (RFC 9110 § 12.5.4,
 * https://www.rfc-editor.org/rfc/rfc9110#field.accept-language). Each request
 * gets its own Localizer, provided to its render by L10nProvider; nothing here
 * touches the process-wide default.
 */

import { type Catalogs, Localizer } from './localizer';

/** The cookie that carries the interface language to server rendering. */
export const LOCALE_COOKIE = 'ah-locale';

/** A BCP 47 tag in canonical form, or undefined for anything else. */
function canonical(tag: string): string | undefined {
  try {
    return Intl.getCanonicalLocales(tag)[0];
  } catch {
    return undefined;
  }
}

/** The locale cookie's tag, unless absent, `auto` or not a BCP 47 tag. */
export function cookieLocale(cookieHeader: string | null | undefined): string | undefined {
  for (const part of (cookieHeader ?? '').split(';')) {
    const [name, ...rest] = part.split('=');
    if (name?.trim() !== LOCALE_COOKIE) continue;
    let value = rest.join('=').trim();
    try {
      value = decodeURIComponent(value);
    } catch {
      return undefined;
    }
    return value === 'auto' ? undefined : canonical(value);
  }
  return undefined;
}

/** `Accept-Language`'s tags by descending weight; `*`, q=0 and invalid tags dropped. */
export function acceptLanguages(header: string | null | undefined): string[] {
  const weighted: { tag: string; q: number; index: number }[] = [];
  (header ?? '').split(',').forEach((item, index) => {
    const [rawTag, ...params] = item.trim().split(';');
    const q = params.map(p => /^\s*q\s*=\s*([0-9.]+)\s*$/i.exec(p)?.[1]).find(v => v !== undefined);
    const weight = q === undefined ? 1 : Number(q);
    const tag = rawTag === undefined || rawTag === '*' ? undefined : canonical(rawTag.trim());
    if (tag !== undefined && Number.isFinite(weight) && weight > 0)
      weighted.push({ tag, q: weight, index });
  });
  return weighted.sort((a, b) => b.q - a.q || a.index - b.index).map(w => w.tag);
}

/** The requested locales of a request: the cookie first, then Accept-Language. */
export function requestLocales(headers: { get(name: string): string | null }): string[] {
  const fromCookie = cookieLocale(headers.get('cookie'));
  const accepted = acceptLanguages(headers.get('accept-language'));
  return fromCookie === undefined ? accepted : [fromCookie, ...accepted];
}

/** The Localizer one server-rendered request renders with. */
export function localizerForRequest(
  headers: { get(name: string): string | null },
  catalogs: Catalogs,
): Localizer {
  return new Localizer(requestLocales(headers), catalogs);
}
