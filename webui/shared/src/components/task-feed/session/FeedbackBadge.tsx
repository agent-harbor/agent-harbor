/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FeedbackBadge -- Small badge indicating pending feedback requests.
 *
 * Displayed on session cards in the task feed when the agent has requested
 * human feedback. Shows "Needs Follow-up" for a single pending request
 * or "N pending" for multiple.
 *
 * **Design**: the shared waiting chip (`.chip.chip-waiting`, AA in both
 * themes, feedback.md FB-24), without the pulse and glow it had (no attention
 * animation on an idle page, PLB-AREQ9). Renders nothing when pendingCount
 * is 0.
 */

import { Show, type JSX } from 'solid-js';

import { format, t, tn } from '../../../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the FeedbackBadge component.
 */
export interface FeedbackBadgeProps {
  /** Number of pending feedback requests */
  pendingCount: number;
}

// =============================================================================
// Component
// =============================================================================

/**
 * FeedbackBadge component for session cards.
 *
 * Renders a small attention-drawing badge when there are pending feedback
 * requests. Renders nothing when pendingCount is 0.
 */
export function FeedbackBadge(props: FeedbackBadgeProps): JSX.Element {
  const label = () => {
    const count = props.pendingCount;
    if (count === 1) {
      return format(t`Needs Follow-up`);
    }
    return format(
      tn(
        '{$count} pending',
        '{$count} pending',
        { count },
        {
          comment: 'count: the number of pending feedback requests on a session card',
        },
      ),
    );
  };
  const ariaLabel = () => {
    const count = props.pendingCount;
    return format(
      tn(
        '{$count} pending feedback request',
        '{$count} pending feedback requests',
        { count },
        {
          comment: 'count: the number of pending feedback requests on a session card',
        },
      ),
    );
  };

  return (
    <Show when={props.pendingCount > 0}>
      <span class="chip chip-waiting" data-testid="feedback-badge" aria-label={ariaLabel()}>
        <svg
          class="h-3 w-3"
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
        {label()}
      </span>
    </Show>
  );
}

export default FeedbackBadge;
