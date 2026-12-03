/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * EX16 — the removal → disabled fail-safe render model. When an admin removes an
 * offered Extension, dependent enablement rows transition to `state = disabled`
 * (retained, not deleted, and pinned) and carry admin remediation. This module
 * turns a {@link ExtensionEnablementEntry} into a framework-agnostic **disabled-card**
 * model (the badge + the remediation markdown that replaces the live surface), so
 * the WebUI settings surface, the marketplace panel, and any `[[ui_plugins]]`
 * host share ONE definition of how a disabled Extension renders.
 *
 * Pure data (no DOM), so it is unit-testable under vitest and reusable by
 * React/native renderers alike. It mirrors the Rust resolver's remediation choice
 * (`ah_extras::enablement::resolve_remediation`): the rendered `remediationFile`
 * markdown when a remediation file is set (falling back to the inline string when
 * the markdown is not yet resolved), else the inline `remediation` string.
 */

import type { ExtensionEnablementEntry } from './types.js';

/** The badge a settings/marketplace row shows for an Extension's enablement state. */
export type ExtensionStateBadge = 'enabled' | 'disabled';

/** The settings badge for one enablement entry (EX16 surfaces disabled state so
 *  it is never invisible). */
export function extraStateBadge(entry: ExtensionEnablementEntry): ExtensionStateBadge {
  return entry.state === 'disabled' ? 'disabled' : 'enabled';
}

/** Whether an enablement entry is disabled and therefore renders a card. */
export function isDisabledExtra(entry: ExtensionEnablementEntry): boolean {
  return entry.state === 'disabled';
}

/**
 * The remediation markdown to render for a disabled Extension: the resolved
 * `remediationFile` markdown when a remediation file is set (falling back to the
 * inline `remediation` string if the markdown has not been resolved), else the
 * inline `remediation` string. `undefined` when the admin attached neither.
 */
export function remediationMarkdown(entry: ExtensionEnablementEntry): string | undefined {
  if (entry.remediationFile !== undefined && entry.remediationFile !== '') {
    return entry.remediationMarkdown ?? entry.remediation;
  }
  return entry.remediation;
}

/** The rendered disabled-card model a UI draws in place of the Extension's surface. */
export interface DisabledExtensionCard {
  /** The Extension name. */
  name: string;
  /** The title (falls back to the name). */
  title: string;
  /** The state badge — always `'disabled'` for a card. */
  badge: 'disabled';
  /** Why the Extension was disabled, for the card header. */
  reason?: string;
  /** The remediation markdown rendered in the card body (see
   *  {@link remediationMarkdown}). */
  markdown?: string;
  /**
   * True when the card REPLACES a live `[[ui_plugins]]` surface
   * (`affectsSessions === false`): the disabled panel is shown instead of the
   * live surface. A session-affecting disabled Extension is simply greyed and never
   * injected — it has no live surface to replace.
   */
  replacesSurface: boolean;
}

/**
 * Build the disabled-card model for a disabled enablement entry, or `null` when
 * the entry is not disabled (an enabled Extension renders its normal row/surface).
 */
export function buildDisabledCard(entry: ExtensionEnablementEntry): DisabledExtensionCard | null {
  if (!isDisabledExtra(entry)) {
    return null;
  }
  // Compute once into a const so the `=== undefined` check narrows it to
  // `string` in the spread below. Calling `remediationMarkdown(entry)` a second
  // time inside the ternary would not narrow (the guard is on a fresh call), so
  // the property would be `string | undefined` — rejected by `markdown?: string`
  // under `exactOptionalPropertyTypes`.
  const markdown = remediationMarkdown(entry);
  return {
    name: entry.name,
    title: entry.title ?? entry.name,
    badge: 'disabled',
    ...(entry.disabledReason === undefined ? {} : { reason: entry.disabledReason }),
    ...(markdown === undefined ? {} : { markdown }),
    // A `[[ui_plugins]]`-only Extension (affectsSessions === false) replaces its live
    // surface with the card; a session-affecting one has no surface to replace.
    replacesSurface: entry.affectsSessions === false,
  };
}
