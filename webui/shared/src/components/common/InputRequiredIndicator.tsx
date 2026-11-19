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

import { BAR_ICON_TONE_CLASS, barIconToneClass } from '../task-details/bar-icon-button.js';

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
}

// =============================================================================
// Component
// =============================================================================

export function InputRequiredIndicator(props: InputRequiredIndicatorProps): JSX.Element {
  const totalCount = () => props.blockedCount + props.feedbackCount;
  const hasBlocked = () => props.blockedCount > 0;

  return (
    // In the status bar the count badge sticks out past the bell's right edge:
    // room after it, so the badge does not run into Next and its key.
    <div
      class={`flex items-center gap-1 ${props.compact ? 'mr-1.5' : ''}`}
      data-testid="input-required-indicator"
    >
      {/* Notification button */}
      <button
        onClick={props.onActivate}
        class={`relative flex items-center justify-center ${props.compact ? 'h-5 w-6' : 'w-8 h-8'} rounded-md cursor-pointer ${
          hasBlocked()
            ? `${BAR_ICON_TONE_CLASS} text-amber-400 hover:bg-amber-500/10`
            : totalCount() > 0
              ? `${BAR_ICON_TONE_CLASS} text-cyan-400 hover:bg-cyan-500/10`
              : barIconToneClass()
        }`}
        title={
          totalCount() > 0
            ? `${totalCount()} task${totalCount() > 1 ? 's' : ''} need${totalCount() === 1 ? 's' : ''} input`
            : 'No input required'
        }
        data-testid="input-required-trigger"
      >
        {/* Bell icon */}
        <svg
          class={props.compact ? 'h-3.5 w-3.5' : 'w-4 h-4'}
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
        >
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M15 17h5l-1.405-1.405A2.032 2.032 0 0118 14.158V11a6.002 6.002 0 00-4-5.659V5a2 2 0 10-4 0v.341C7.67 6.165 6 8.388 6 11v3.159c0 .538-.214 1.055-.595 1.436L4 17h5m6 0v1a3 3 0 11-6 0v-1m6 0H9"
          />
        </svg>

        {/* Counter badge */}
        <Show when={totalCount() > 0}>
          <span
            class={`absolute -top-0.5 -right-0.5 flex items-center justify-center min-w-[14px] h-3.5 px-0.5 rounded-full text-[8px] font-bold text-surface-page ${
              hasBlocked() ? 'bg-amber-400/85' : 'bg-cyan-500/85'
            }`}
          >
            {totalCount()}
          </span>
        </Show>
      </button>
    </div>
  );
}

export default InputRequiredIndicator;
