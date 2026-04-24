/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * InputRequiredIndicator — Header bar indicator for tasks needing input.
 *
 * Shows a notification icon with counter badge. Two urgency levels:
 * blocked (amber) and feedback (cyan). Includes watching mode toggle.
 */

import { Show, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export interface InputRequiredIndicatorProps {
  /** Number of blocked tasks (agent stopped, high urgency) */
  blockedCount: number;
  /** Number of feedback requests (agent still working, normal urgency) */
  feedbackCount: number;
  /** Whether watching mode is active */
  isWatching: boolean;
  /** Toggle watching mode */
  onToggleWatching: () => void;
  /** Open the input required modal */
  onOpenModal: () => void;
}

// =============================================================================
// Component
// =============================================================================

export function InputRequiredIndicator(props: InputRequiredIndicatorProps): JSX.Element {
  const totalCount = () => props.blockedCount + props.feedbackCount;
  const hasBlocked = () => props.blockedCount > 0;

  return (
    <div class="flex items-center gap-1" data-testid="input-required-indicator">
      {/* Notification button */}
      <button
        onClick={props.onOpenModal}
        class={`relative flex items-center justify-center w-8 h-8 rounded cursor-pointer transition-colors ${
          hasBlocked()
            ? 'text-amber-400 hover:bg-amber-500/10'
            : totalCount() > 0
              ? 'text-cyan-400 hover:bg-cyan-500/10'
              : 'text-muted hover:text-primary hover:bg-surface-hover/50'
        }`}
        title={
          totalCount() > 0
            ? `${totalCount()} task${totalCount() > 1 ? 's' : ''} need${totalCount() === 1 ? 's' : ''} input`
            : 'No input required'
        }
        data-testid="input-required-trigger"
      >
        {/* Bell icon */}
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
            class={`absolute -top-0.5 -right-0.5 flex items-center justify-center min-w-[16px] h-4 px-1 rounded-full text-[8px] font-bold text-surface-page ${
              hasBlocked() ? 'bg-amber-400' : 'bg-cyan-500'
            }`}
          >
            {totalCount()}
          </span>
        </Show>
      </button>

      {/* Watching mode toggle */}
      <button
        onClick={props.onToggleWatching}
        class={`flex items-center justify-center w-7 h-7 rounded cursor-pointer transition-colors ${
          props.isWatching
            ? 'text-cyan-400 bg-cyan-500/10'
            : 'text-muted hover:text-primary hover:bg-surface-hover/50'
        }`}
        title={
          props.isWatching ? 'Watching: auto-show modal for new input' : 'Enable watching mode'
        }
        data-testid="watching-mode-toggle"
      >
        {/* Eye icon */}
        <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <Show
            when={props.isWatching}
            fallback={
              <>
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M13.875 18.825A10.05 10.05 0 0112 19c-4.478 0-8.268-2.943-9.543-7a9.97 9.97 0 011.563-3.029m5.858.908a3 3 0 114.243 4.243M9.878 9.878l4.242 4.242M9.88 9.88l-3.29-3.29m7.532 7.532l3.29 3.29M3 3l3.59 3.59m0 0A9.953 9.953 0 0112 5c4.478 0 8.268 2.943 9.543 7a10.025 10.025 0 01-4.132 5.411m0 0L21 21"
                />
              </>
            }
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M15 12a3 3 0 11-6 0 3 3 0 016 0z"
            />
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M2.458 12C3.732 7.943 7.523 5 12 5c4.478 0 8.268 2.943 9.542 7-1.274 4.057-5.064 7-9.542 7-4.477 0-8.268-2.943-9.542-7z"
            />
          </Show>
        </svg>
      </button>
    </div>
  );
}

export default InputRequiredIndicator;
