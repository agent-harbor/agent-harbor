/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InputRequiredIndicator — Header bar indicator for tasks needing input.
 *
 * Shows a notification icon with counter badge. Two urgency levels:
 * blocked (amber) and feedback (cyan). The app lists the waiting items when
 * it is clicked, beside Prev / Next (specs/Inbox-Prioritization.md
 * § "Navigation: Prev and Next beside the Bell"); the Input Required Modal and
 * its auto-show toggle are retired.
 */

import { Show, type JSX } from 'solid-js';

import {
  BAR_ICON_ON_FILL_CLASS,
  BAR_ICON_TONE_CLASS,
  barIconToneClass,
} from '../task-details/bar-icon-button.js';

// =============================================================================
// Types
// =============================================================================

export interface InputRequiredIndicatorProps {
  /** Number of blocked tasks (agent stopped, high urgency) */
  blockedCount: number;
  /** Number of feedback requests (agent still working, normal urgency) */
  feedbackCount: number;
  /** The bell was clicked (the app lists the waiting items). */
  onActivate: () => void;
  /** The status bar's size: a 24 x 20 px button instead of 32 px. */
  compact?: boolean;
  /** Its list is open: the button shows pressed. */
  open?: boolean;
}

// =============================================================================
// Component
// =============================================================================

export function InputRequiredIndicator(props: InputRequiredIndicatorProps): JSX.Element {
  const totalCount = () => props.blockedCount + props.feedbackCount;
  const hasBlocked = () => props.blockedCount > 0;

  // Open shows as the pressed fill; the glyph keeps its urgency tone in
  // every state (STAT-10), so opening the list never hides what waits.
  const tone = () =>
    hasBlocked()
      ? `${BAR_ICON_TONE_CLASS} text-status-waiting ${props.open ? BAR_ICON_ON_FILL_CLASS : 'hover:bg-status-waiting-bg'}`
      : totalCount() > 0
        ? `${BAR_ICON_TONE_CLASS} text-brand ${props.open ? BAR_ICON_ON_FILL_CLASS : 'hover:bg-brand-subtle'}`
        : barIconToneClass(props.open);
  const title = () =>
    totalCount() > 0
      ? `${totalCount()} task${totalCount() > 1 ? 's' : ''} need${totalCount() === 1 ? 's' : ''} input`
      : 'No input required';
  const bell = () => (
    <svg
      class="h-4 w-4 flex-none"
      fill="none"
      stroke="currentColor"
      viewBox="0 0 24 24"
      aria-hidden="true"
    >
      <path
        stroke-linecap="round"
        stroke-linejoin="round"
        stroke-width="2"
        d="M15 17h5l-1.405-1.405A2.032 2.032 0 0118 14.158V11a6.002 6.002 0 00-4-5.659V5a2 2 0 10-4 0v.341C7.67 6.165 6 8.388 6 11v3.159c0 .538-.214 1.055-.595 1.436L4 17h5m6 0v1a3 3 0 11-6 0v-1m6 0H9"
      />
    </svg>
  );
  // The pill takes the glyph's own tone (one amber, one brand; light used two
  // ambers). Its numeral: dark on the amber in both themes, the inverse text
  // on the brand fill.
  const countClass = () =>
    `rounded-full font-bold ${
      hasBlocked()
        ? // Light: the waiting tint with its text token, not a heavy brown disc.
          'bg-status-waiting text-on-waiting [:root.light_&]:bg-status-waiting/20 [:root.light_&]:text-status-waiting-text'
        : 'bg-brand text-on-brand'
    }`;

  return (
    <div class="flex items-center gap-1" data-testid="input-required-indicator">
      <Show
        when={props.compact}
        fallback={
          <button
            onClick={props.onActivate}
            class={`relative flex items-center justify-center w-8 h-8 rounded-md cursor-pointer ${tone()}`}
            title={title()}
            aria-expanded={props.open ?? false}
            data-testid="input-required-trigger"
          >
            {bell()}
            <Show when={totalCount() > 0}>
              <span
                class={`absolute -top-0.5 -right-0.5 flex items-center justify-center min-w-4 h-4 px-1 text-[11px] leading-none tabular-nums ${countClass()}`}
              >
                {totalCount()}
              </span>
            </Show>
          </button>
        }
      >
        {/* The status bar's bell: its number inside the button, after the
            bell, so it never runs over a neighbour (the operator, 2026-11-19);
            one width for no, one or two digits, so the hints after it never
            shift as items arrive (STAT-8). */}
        <button
          onClick={props.onActivate}
          class={`flex h-5 min-w-12 flex-none items-center gap-1 rounded-md px-1 cursor-pointer ${tone()}`}
          title={title()}
          aria-label={title()}
          aria-expanded={props.open ?? false}
          data-testid="input-required-trigger"
        >
          {bell()}
          <Show when={totalCount() > 0}>
            <span
              class={`inline-flex h-4 min-w-4 items-center justify-center px-1 text-[11px] leading-none tabular-nums ${countClass()}`}
              data-testid="input-required-count"
            >
              {totalCount()}
            </span>
          </Show>
        </button>
      </Show>
    </div>
  );
}

export default InputRequiredIndicator;
