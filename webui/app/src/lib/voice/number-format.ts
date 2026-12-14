/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Decimal numbers in the interface language (specs/Localization.md § WebUI):
 * a duration such as "1.25" is written with the locale's decimal separator
 * ("1,25" in de) instead of `toFixed`'s fixed ".". The unit stays in the
 * message around the number, so a translation can move or rename it.
 */

import { currentLocalizer, useProvidedLocalizer } from '@agent-harbor/webui-shared/l10n';

/** The resolved interface locale: the render's provider (per request on the server), else the default. */
function interfaceLocale(): string {
  return (useProvidedLocalizer() ?? currentLocalizer()).locale;
}

/**
 * `value` with exactly `digits` fraction digits and no grouping, in the
 * interface locale; "1.25" in English, as `value.toFixed(digits)` wrote it.
 * Reading the locale tracks it, so a caller inside a render follows a
 * locale change.
 *
 * Intl.NumberFormat: https://developer.mozilla.org/docs/Web/JavaScript/Reference/Global_Objects/Intl/NumberFormat
 */
export function formatDecimal(value: number, digits: number): string {
  const options: Intl.NumberFormatOptions = {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
    useGrouping: false,
  };
  // Round as toFixed does (the binary value, so 2.675 -> "2.67", the
  // English the page always showed), then let Intl only localize that exact
  // decimal string. Formatting the number itself would round its shortest
  // decimal instead ("2.68") and write -0 as "-0.00".
  const fixed = (Object.is(value, -0) ? 0 : value).toFixed(digits) as `${number}`;
  try {
    return new Intl.NumberFormat(interfaceLocale(), options).format(fixed);
  } catch {
    // A locale tag Intl does not accept (a pseudo-locale on an old engine):
    // English digits rather than no number.
    return new Intl.NumberFormat('en', options).format(fixed);
  }
}
