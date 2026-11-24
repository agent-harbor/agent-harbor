// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, Show } from 'solid-js';

interface FeedbackBadgeProps {
  pendingCount: number;
  onClick?: () => void;
}

/**
 * The questions waiting in a session (the retired header badge, TDP-AREQ18;
 * feedback.md FB-24): the shared waiting chip, "Question" or "N questions",
 * at the 24 px minimum target.
 */
export const FeedbackBadge: Component<FeedbackBadgeProps> = props => {
  return (
    <Show when={props.pendingCount > 0}>
      <button
        type="button"
        onClick={props.onClick}
        class="chip chip-waiting h-6 cursor-pointer px-2 transition-colors hover:bg-status-waiting/25 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand"
        data-testid="feedback-badge"
      >
        {props.pendingCount === 1 ? 'Question' : `${props.pendingCount} questions`}
      </button>
    </Show>
  );
};

export default FeedbackBadge;
