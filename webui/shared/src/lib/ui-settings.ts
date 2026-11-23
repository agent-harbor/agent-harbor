/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's user settings that the browser keeps: the user layer of
 * `ui.activity.verbosity` (specs/Activity-Feed-Presentation.md, AFP-AREQ4) and
 * `ui.timeline.scrub` (specs/WebUI-Task-Details-Page.md, TDP-AREQ7). The URL
 * is the environment layer: `?verbosity=2` or `?scrub=hover` overrides the
 * saved value for that page. A missing or unreadable store gives the default.
 */

import { DEFAULT_VERBOSITY, parseVerbosity, type Verbosity } from './activity-presentation.js';

export type ScrubMode = 'click' | 'hover';

const KEYS = {
  'ui.activity.verbosity': 'ah.ui.activity.verbosity',
  'ui.timeline.scrub': 'ah.ui.timeline.scrub',
} as const;

const URL_PARAMS = {
  'ui.activity.verbosity': 'verbosity',
  'ui.timeline.scrub': 'scrub',
} as const;

type SettingName = keyof typeof KEYS;

function stored(name: SettingName): string | null {
  try {
    return globalThis.localStorage?.getItem(KEYS[name]) ?? null;
  } catch {
    return null;
  }
}

function fromUrl(name: SettingName): string | null {
  try {
    const search = globalThis.location?.search;
    return search ? new URLSearchParams(search).get(URL_PARAMS[name]) : null;
  } catch {
    return null;
  }
}

function save(name: SettingName, value: string): void {
  try {
    globalThis.localStorage?.setItem(KEYS[name], value);
  } catch {
    /* a private window: the change holds for this page only */
  }
}

/** `ui.activity.verbosity`: the URL's, else the saved, else the default (1). */
export function readVerbositySetting(): Verbosity {
  const value = fromUrl('ui.activity.verbosity') ?? stored('ui.activity.verbosity');
  return value === null ? DEFAULT_VERBOSITY : parseVerbosity(value);
}

/** Saves the level as the user's `ui.activity.verbosity`. */
export function saveVerbositySetting(level: Verbosity): void {
  save('ui.activity.verbosity', String(level));
}

/** `ui.timeline.scrub`: `click` (the default) or `hover`. */
export function readScrubSetting(): ScrubMode {
  const value = fromUrl('ui.timeline.scrub') ?? stored('ui.timeline.scrub');
  return value === 'hover' ? 'hover' : 'click';
}

/** Saves the user's `ui.timeline.scrub`. */
export function saveScrubSetting(mode: ScrubMode): void {
  save('ui.timeline.scrub', mode);
}
