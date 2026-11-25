/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The account theme preference's stand-in (specs/Design-System/Themes.md
 * THM-8k): the account's `theme` kept in memory, for stories and tests. It
 * can play a hub that keeps no preferences (`unavailable`: not signed in, an
 * older hub) and one that does not answer (`failing`: offline).
 */

import type { ThemeSetting } from '@agent-harbor/webui-shared/lib/themes';

import { ThemePreferenceUnavailable, type ThemePreferenceService } from '../lib/theme-account-sync';

export interface StandInThemePreferenceOptions {
  /** The account's stored `theme` (any string: a newer release's id too). */
  theme?: string;
  /** The hub keeps no preferences for this viewer. */
  unavailable?: boolean;
  /** Every call fails without an answer. */
  failing?: boolean;
}

export interface StandInThemePreferenceService extends ThemePreferenceService {
  /** The account's value now. */
  readonly stored: () => string | undefined;
  /** Every value written, in order. */
  readonly writes: ThemeSetting[];
  /** Changes how the hub answers from now on. */
  set(options: StandInThemePreferenceOptions): void;
}

export function createStandInThemePreferenceService(
  initial: StandInThemePreferenceOptions = {},
): StandInThemePreferenceService {
  let options = { ...initial };
  let stored = initial.theme;
  const writes: ThemeSetting[] = [];
  const check = () => {
    if (options.unavailable) throw new ThemePreferenceUnavailable();
    if (options.failing) throw new Error('offline');
  };
  return {
    stored: () => stored,
    writes,
    set(next) {
      options = { ...options, ...next };
      if ('theme' in next) stored = next.theme;
    },
    read: async () => {
      check();
      return stored;
    },
    write: async setting => {
      check();
      writes.push(setting);
      stored = setting;
    },
  };
}
