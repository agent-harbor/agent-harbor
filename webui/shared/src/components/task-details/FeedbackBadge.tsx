// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { Component, Show } from 'solid-js';

interface FeedbackBadgeProps {
  pendingCount: number;
  onClick?: () => void;
}

/** Amber badge indicating feedback is required */
export const FeedbackBadge: Component<FeedbackBadgeProps> = props => {
  return (
    <Show when={props.pendingCount > 0}>
      <button
        onClick={props.onClick}
        class="inline-flex items-center gap-1 rounded-full px-2.5 py-1 bg-amber-900/30 border border-amber-500/50 text-amber-300 text-xs font-semibold cursor-pointer hover:bg-amber-900/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400 transition-colors"
      >
        {'\u26A0'} Feedback Required
        <Show when={props.pendingCount > 1}>
          <span class="inline-flex items-center justify-center w-[18px] h-[18px] rounded-full bg-amber-500 text-gray-950 text-[10px]">
            {props.pendingCount}
          </span>
        </Show>
      </button>
    </Show>
  );
};

export default FeedbackBadge;
