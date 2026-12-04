/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChatGPT's reasoning ("intelligence" / "power") control: reading its state
 * and describing a fallback when the requested level is not offered.
 *
 * Observed on chatgpt.com, 2026-12-02 (Pro and Pro-Max accounts): the
 * `button[aria-label="Select ChatGPT model"]` menu holds a row
 * `[role="menuitem"][data-reasoning-slider]` (aria-label "Power") whose
 * `aria-describedby` names an `aria-live` status such as "Extra High, 4 of 5."
 * or "Pro, 5 of 5."; inside it, `[data-model-picker-power-slider]` wraps a
 * Radix slider (`role="slider"`, `aria-valuemin="0"`, `aria-valuemax="4"`,
 * `aria-valuenow`), and the menu header shows the step's label in
 * `[data-effort-only]` (with `data-maximum="true"` on the top step).
 */

import type { CapabilityNotice } from '../types.js';

/** State of the power slider, as {@link readChatGptPowerSlider} reads it. */
export interface ChatGptPowerSliderState {
  /** Label of the current step ("Instant", "Extra High", "Pro", …), or null. */
  label: string | null;
  /** Current step, 0-based, or null when unreadable. */
  step: number | null;
  /** Number of steps, or null when unreadable. */
  steps: number | null;
  /** Whether the slider is marked locked (`data-locked="true"`). */
  locked: boolean;
}

/**
 * In-page reader for the power slider. Self-contained: it is serialized into
 * the page by `frame.evaluate`. Returns null when no slider is rendered.
 */
export function readChatGptPowerSlider(): ChatGptPowerSliderState | null {
  const root = document.querySelector('[data-model-picker-power-slider]');
  if (!root) return null;
  const thumb = root.querySelector('[role="slider"]');
  const num = (v: string | null | undefined): number | null =>
    v != null && /^\d+$/.test(v) ? Number.parseInt(v, 10) : null;
  const step = num(thumb?.getAttribute('aria-valuenow'));
  const max = num(thumb?.getAttribute('aria-valuemax'));
  const min = num(thumb?.getAttribute('aria-valuemin')) ?? 0;

  // Label sources, most specific first: the row's aria-live status
  // ("Pro, 5 of 5."), the header's effort label, the pre-2026-12 class.
  let label: string | null = null;
  const row = root.closest('[data-reasoning-slider]');
  for (const id of (row?.getAttribute('aria-describedby') || '').split(/\s+/)) {
    const status = id ? document.getElementById(id)?.textContent?.trim() : '';
    const m = status ? /^(.+?),\s*\d+\s+of\s+\d+\.?$/.exec(status) : null;
    if (m) {
      label = m[1].trim();
      break;
    }
  }
  if (!label) {
    label =
      document.querySelector('[data-effort-only]')?.textContent?.trim() ||
      document.querySelector('[class*="ViewToggleEffortLabel"]')?.textContent?.trim() ||
      null;
  }
  const locked = root.querySelector('[data-locked="true"]') !== null;
  return { label, step, steps: max !== null ? max - min + 1 : null, locked };
}

/**
 * ChatGPT plan names (`account.planType` of `/api/auth/session`) that do not
 * include the Pro models: OpenAI help center, "GPT-6 and other models in
 * ChatGPT" (read 2026-12-02) lists Pro for the Pro, Business and Enterprise
 * plans and not for Free, Go or Plus.
 */
const PLANS_WITHOUT_PRO = new Set(['free', 'go', 'plus']);

/**
 * Describe a reasoning-level fallback as a typed notice.
 *
 * The reason is read from the account's plan: a plan that does not include
 * the level means `not_offered`; a plan that includes it (or a locked
 * slider) means its allowance is used up until the reset (`quota_exhausted`).
 * With no plan known, a missing top level is taken as `quota_exhausted`, since
 * the Pro step is the one ChatGPT withdraws when the allowance runs out.
 */
export function chatGptLevelFallbackNotice(
  capability: string,
  requested: string,
  used: string,
  account: { plan?: string; locked?: boolean },
): CapabilityNotice {
  const plan = account.plan?.toLowerCase();
  const reason: CapabilityNotice['reason'] =
    plan && PLANS_WITHOUT_PRO.has(plan) && /pro/i.test(requested) && !account.locked
      ? 'not_offered'
      : 'quota_exhausted';
  const why =
    reason === 'not_offered'
      ? `the account's plan (${plan}) does not include it`
      : `it is not selectable right now (allowance used up or locked${plan ? `; plan ${plan}` : ''})`;
  return {
    capability,
    requested,
    used,
    reason,
    message: `ChatGPT "${requested}" is unavailable: ${why}; answered at "${used}"`,
  };
}
