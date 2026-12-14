// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The localizer per render (specs/Localization.md § WebUI, "Server
 * rendering"; fleet-review-2's finding on l10n-ah/webui): two renders under
 * different providers format in their own locale, side by side, and `format`
 * outside a provider uses the process default.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { format, L10nContext, T } from './index';
import { __msg, type Catalogs, Localizer } from './localizer';

const catalogs: Catalogs = {
  de: { fixture: { 't-5hhb7sf69eyhk': 'Entwurf speichern' } },
  es: { fixture: { 't-5hhb7sf69eyhk': 'Guardar borrador' } },
};
const saveDraft = __msg('fixture', 't-5hhb7sf69eyhk', 'Save draft');

/** What `format` returns inside a provider of `localizer`. */
function renderWith(localizer: Localizer): string {
  return createRoot(dispose => {
    const result = L10nContext.Provider({
      value: () => localizer,
      get children() {
        return format(saveDraft);
      },
    }) as unknown;
    // A Provider returns its children as (nested) memos: read them to the value.
    let text = result;
    while (typeof text === 'function') text = (text as () => unknown)();
    dispose();
    return String(text);
  });
}

describe('l10n provider', () => {
  it('l10n_locale_per_render', () => {
    const de = new Localizer(['de'], catalogs);
    const es = new Localizer(['es'], catalogs);
    // Two renders interleaved, as concurrent server requests would be.
    expect([renderWith(de), renderWith(es), renderWith(de)]).toEqual([
      'Entwurf speichern',
      'Guardar borrador',
      'Entwurf speichern',
    ]);
    // Outside any provider: the process default (English until setLocale).
    expect(format(saveDraft)).toBe('Save draft');
  });
});

describe('<T>', () => {
  it('renders a message in the provided locale', () => {
    const de = new Localizer(['de'], catalogs);
    const text = createRoot(dispose => {
      const result = L10nContext.Provider({
        value: () => de,
        get children() {
          return T({ msg: saveDraft });
        },
      }) as unknown;
      let value = result;
      while (typeof value === 'function') value = (value as () => unknown)();
      dispose();
      return String(value);
    });
    expect(text).toBe('Entwurf speichern');
  });
});
