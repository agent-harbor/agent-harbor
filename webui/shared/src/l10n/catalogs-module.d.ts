/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// The module the l10n Vite plugin serves as virtual:ah-l10n/catalogs
// (tooling/plugin.ts; specs/Localization.md § Catalog providers selected at
// build time). A script file: a top-level import would make it a module and
// turn this declaration into an augmentation.

declare module 'virtual:ah-l10n/catalogs' {
  /** The `static` provider's compiled catalogs: locale → namespace → key → message. */
  export const catalogs: Record<string, Record<string, Record<string, string>>>;
  /** The `assets` provider's lazy loaders: locale → namespace → module of key → message. */
  export const loaders: Record<
    string,
    Record<string, () => Promise<{ default: Record<string, string> }>>
  >;
  /** Each offered (translated) locale's review status; `machine` is labelled "beta". */
  export const reviews: Record<string, 'machine' | 'native'>;
}
