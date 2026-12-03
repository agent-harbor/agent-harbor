/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mapping `ah ask` thinking levels onto Gemini's mode picker.
 *
 * Two picker generations are handled:
 *
 * - **Flat menu (2026-07 .. 2026-11):** the model rows and the thinking modes
 *   ("Extended thinking …", "Deep Think Max parallel reasoning") are sibling
 *   rows; `deep-think` clicks the "Deep Think" row.
 * - **Gemini 4 picker (observed 2026-12-02):** `menuitemradio` model rows
 *   "Auto — Adapts to your needs", "Everyday help — 4 Hydrogen",
 *   "Deeper analysis — 4 Neon", "Code & complex work — 4 Carbon", then a
 *   "Thinking level" row (`gem-menu-item[value="thinking_level"]`) whose
 *   submenu offers Low ("Fast and efficient"), Medium ("Balanced depth") and
 *   High ("Extra thorough"). There is no Deep Think row. Google moved Deep
 *   Think to a thinking level of Gemini 3.1 Pro in 2026, then told Ultra users
 *   that Argon would "replace Deep Think" (9to5Google, 2026-10-22); Neon
 *   replaced Argon and 3.1 Pro left the picker (9to5Google, 2026-11-18). So
 *   `deep-think` now means the deep-reasoning model ("Deeper analysis", the
 *   Argon successor; "Code & complex work" when it is the only one) at the
 *   High thinking level, reported as a `superseded` notice.
 */

import type { CapabilityNotice } from '../types.js';

/** Legacy flat-menu row prefixes per `ah ask` level. */
const LEGACY_ROWS: Record<string, string> = {
  'deep-think': 'Deep Think',
  xthink: 'Deep Think',
  think: 'Extended',
  instant: 'Standard',
};

/** Gemini 4 "Thinking level" submenu label per `ah ask` level. */
const THINKING_LEVELS: Record<string, string> = {
  instant: 'Low',
  think: 'Medium',
  xthink: 'High',
  'deep-think': 'High',
};

/** Deep-reasoning model rows, most preferred first (Gemini 4 picker). */
const DEEP_MODELS = ['Deeper analysis', 'Code & complex work'];

/** What to click in the picker for one request. */
export interface GeminiThinkingPlan {
  /** Flat-menu row to click (legacy picker). */
  legacyRow?: string;
  /** Model row to select first (Gemini 4 picker). */
  model?: string;
  /** "Thinking level" submenu entry to select (Gemini 4 picker). */
  thinking?: string;
  /** Close the menu without selecting anything ("Standard" in the flat menu). */
  noop?: boolean;
  /** How the request was mapped when it could not be honoured literally. */
  notice?: CapabilityNotice;
}

const norm = (s: string) => s.replace(/\s+/g, ' ').trim();

/**
 * Plan the clicks for `level` given the top-level picker rows' texts.
 *
 * @param level - `ah ask` thinking level, or a literal row label
 * @param rows - the text of each row of the open mode menu
 */
export function planGeminiThinking(level: string, rows: string[]): GeminiThinkingPlan {
  const labels = rows.map(norm).filter(Boolean);
  const startsWith = (prefix: string) =>
    labels.find(l => l.toLowerCase().startsWith(prefix.toLowerCase()));

  const legacy = LEGACY_ROWS[level] ?? level;
  if (legacy === 'Standard' && !startsWith('Thinking level')) {
    return { noop: true };
  }
  if (startsWith(legacy)) {
    return { legacyRow: legacy };
  }

  if (startsWith('Thinking level')) {
    const thinking = THINKING_LEVELS[level];
    if (!thinking) {
      return { thinking: level };
    }
    if (level !== 'deep-think') {
      return { thinking };
    }
    const model = DEEP_MODELS.find(m => startsWith(m));
    const used = model ? `${model} + Thinking level ${thinking}` : `Thinking level ${thinking}`;
    return {
      ...(model ? { model } : {}),
      thinking,
      notice: {
        capability: 'deep-think',
        requested: 'Deep Think',
        used,
        reason: 'superseded',
        message: `Gemini no longer offers Deep Think (Gemini 4 picker); used ${used}`,
      },
    };
  }

  return {
    noop: true,
    notice: {
      capability: level,
      requested: legacy,
      reason: 'not_offered',
      message: `Gemini's mode menu offers neither "${legacy}" nor a thinking level (rows: ${labels.join(' | ')}); answered with the current mode`,
    },
  };
}
