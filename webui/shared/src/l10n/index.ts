// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `@agent-harbor/webui-shared/l10n`: the WebUI's localization runtime
 * (specs/Localization.md § WebUI, § Message API, L10N-AREQ2..5), shared by
 * `webui/app`, `webui/admin` and the Electron renderer.
 *
 * Application code names messages with `` t`…` ``, `tn(…)` and the generated
 * `msg` typed IDs, which the l10n Vite plugin rewrites at build time, and shows
 * them with `format(msg)`. The current localizer is a Solid signal, so changing
 * the locale re-renders without a reload.
 */

import { createSignal } from 'solid-js';

import { type Catalogs, Localizer, type Msg } from './localizer';
import { useProvidedLocalizer } from './provider';

export { L10nContext, L10nProvider, useProvidedLocalizer } from './provider';

export { type Catalogs, directionOf, Localizer, type Msg, verbatim, __msg } from './localizer';
export { negotiate, requestedLocales, SOURCE_LOCALE } from './negotiate';
export { PSEUDO_LOCALES, type Pseudo } from './pseudo';

const NOT_COMPILED =
  'the l10n Vite plugin did not rewrite this call: add ahL10nPlugin() to the Vite or Vitest config of this package';

/**
 * A message named by its English text: `` t`Save draft` ``,
 * `` t`${user} replied` ``, `` t({ ctx: "verb" })`Open` ``,
 * `` t({ vars: { gender } })`${user} is online` ``. Rewritten at build time;
 * reaching this function means the plugin is missing.
 */
export function t(..._args: unknown[]): never {
  throw new Error(`t\`…\`: ${NOT_COMPILED}`);
}

/** A message whose only variation is plural: `tn("{$count} file", "{$count} files", { count })`. */
export function tn(
  _singular: string,
  _plural: string,
  _args: Record<string, number | string>,
): Msg {
  throw new Error(`tn(…): ${NOT_COMPILED}`);
}

const [localizer, setLocalizer] = createSignal(new Localizer(['en'], {}));

/** The current localizer (a Solid signal: reading it tracks locale changes). */
export const currentLocalizer = localizer;

/** Formats a message in the current locale. */
export function format(msg: Msg): string {
  // The nearest L10nProvider's localizer during a render (per request on the
  // server), else the process default (event handlers, tests).
  return (useProvidedLocalizer() ?? localizer()).format(msg);
}

/**
 * Sets the interface language: `requested` is the account preference or the
 * browser's languages, `catalogs` the compiled catalogs loaded for it.
 */
export function setLocale(
  requested: readonly string[],
  catalogs: Catalogs,
  offerPseudo = false,
): Localizer {
  const next = new Localizer(requested, catalogs, offerPseudo);
  setLocalizer(next);
  if (typeof document !== 'undefined') {
    document.documentElement.lang = next.locale;
    document.documentElement.dir = next.dir;
  }
  return next;
}
