// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The locale of a server-rendered request (specs/Localization.md § WebUI,
 * "Server rendering"): the locale cookie first, then Accept-Language by
 * weight; and setLocale never writes the process-wide default on the server
 * (fleet-review-2's SSR finding on part 3). This suite runs in the node
 * environment with Solid's server build, as server rendering does.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import {
  acceptLanguages,
  cookieLocale,
  currentLocalizer,
  defaultLocalizer,
  format,
  L10nContext,
  localizerForRequest,
  requestLocales,
  setLocale,
} from './index';
import { __msg, type Catalogs } from './localizer';

const catalogs: Catalogs = { de: { fixture: { 't-5hhb7sf69eyhk': 'Entwurf speichern' } } };
const saveDraft = __msg('fixture', 't-5hhb7sf69eyhk', 'Save draft');
const headers = (values: Record<string, string>) => new Headers(values);

describe('l10n request locale', () => {
  it('reads the locale cookie, ignoring auto and invalid tags', () => {
    expect(cookieLocale('theme=dark; ah-locale=de-AT; x=1')).toBe('de-AT');
    expect(cookieLocale('ah-locale=pt%2DBR')).toBe('pt-BR');
    expect(cookieLocale('ah-locale=auto')).toBeUndefined();
    expect(cookieLocale('ah-locale=not a tag!')).toBeUndefined();
    expect(cookieLocale('other=de')).toBeUndefined();
    expect(cookieLocale(null)).toBeUndefined();
  });

  it('orders Accept-Language by weight, dropping * and q=0', () => {
    expect(acceptLanguages('fr;q=0.5, de-DE, en;q=0.8, *;q=0.1, es;q=0')).toEqual([
      'de-DE',
      'en',
      'fr',
    ]);
    // Equal weights keep the header's order.
    expect(acceptLanguages('ja, bg')).toEqual(['ja', 'bg']);
    expect(acceptLanguages('')).toEqual([]);
  });

  it('puts the cookie before Accept-Language and negotiates per request', () => {
    expect(
      requestLocales(headers({ cookie: 'ah-locale=de', 'accept-language': 'fr, en' })),
    ).toEqual(['de', 'fr', 'en']);
    const german = localizerForRequest(headers({ 'accept-language': 'de-AT, en;q=0.5' }), catalogs);
    expect(german.locale).toBe('de');
    expect(german.format(saveDraft)).toBe('Entwurf speichern');
    // No usable preference, or none with a catalog: English.
    expect(localizerForRequest(headers({}), catalogs).locale).toBe('en');
    expect(localizerForRequest(headers({ 'accept-language': 'ja' }), catalogs).locale).toBe('en');
  });

  it('bounds the work per request and negotiates each request once', () => {
    // Only the first 16 entries are read: a 17th 'de' is ignored.
    const many = `${Array.from({ length: 16 }, (_, i) => `x${i};q=0.1`).join(', ')}, de`;
    expect(acceptLanguages(many)).not.toContain('de');
    const request = headers({ 'accept-language': 'de' });
    expect(localizerForRequest(request, catalogs)).toBe(localizerForRequest(request, catalogs));
    // Other catalogs, or another request: its own localizer.
    expect(localizerForRequest(request, {})).not.toBe(localizerForRequest(request, catalogs));
  });

  it('never writes the process default on the server; a request reaches its render by provider', () => {
    // No document here: this is the server.
    expect(typeof document).toBe('undefined');
    const returned = setLocale(['de'], catalogs);
    expect(returned.locale).toBe('de');
    // The shared default is untouched, so another request cannot see German.
    expect(defaultLocalizer().locale).toBe('en');
    expect(format(saveDraft)).toBe('Save draft');
    // Inside a provider, currentLocalizer and format read the request's localizer.
    const request = localizerForRequest(headers({ cookie: 'ah-locale=de' }), catalogs);
    createRoot(dispose => {
      L10nContext.Provider({
        value: () => request,
        get children() {
          expect(currentLocalizer().locale).toBe('de');
          expect(format(saveDraft)).toBe('Entwurf speichern');
          return null;
        },
      });
      dispose();
    });
  });
});
