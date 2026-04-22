/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * HeroCard -- Currently active card with special styling and elapsed timer.
 *
 * The HeroCard wraps an activity card to indicate it is the currently executing
 * action. Features include:
 * - Accent border (cyan) indicating it's the active card
 * - Elapsed time display updating every second during execution
 * - Static timestamp after completion
 * - Docking behavior when scrolled out of view
 * - Stop button for running commands
 *
 * **M0.6 Implementation**: Hero card for active actions in timeline.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions, 0.7s for decorative
 */

import {
  createSignal,
  Show,
  type JSX,
  type ParentComponent,
  createEffect,
  onCleanup,
} from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the HeroCard component.
 */
export interface HeroCardProps {
  /** The elapsed time in milliseconds */
  elapsedMs: number;
  /** Whether the action is currently running */
  isRunning: boolean;
  /** Whether the card is docked to bottom (scrolled out of view) */
  isDocked?: boolean;
  /** Callback when stop button is clicked */
  onStop?: () => void;
  /** Callback when undock/return-to-position is clicked */
  onUndock?: () => void;
  /** Children content (the wrapped card) */
  children: JSX.Element;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Formats elapsed time in milliseconds to MM:SS format.
 *
 * @param elapsedMs - Elapsed time in milliseconds
 * @returns Formatted time string (e.g., "01:23", "00:05")
 */
export function formatElapsedTime(elapsedMs: number): string {
  // Handle negative values
  if (elapsedMs < 0) {
    elapsedMs = 0;
  }

  const totalSeconds = Math.floor(elapsedMs / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;

  const minutesStr = String(minutes).padStart(2, '0');
  const secondsStr = String(seconds).padStart(2, '0');

  return `${minutesStr}:${secondsStr}`;
}

// =============================================================================
// Component
// =============================================================================

/**
 * HeroCard component for displaying the currently active action.
 *
 * Wraps an activity card with hero styling:
 * - Cyan accent border indicating active status
 * - Elapsed time display (MM:SS format)
 * - Stop button for running commands
 * - Docking support for visibility when scrolled
 */
export const HeroCard: ParentComponent<HeroCardProps> = props => {
  // Animation pulse for running state
  const [isPulsing, setIsPulsing] = createSignal(false);

  // Set up pulse animation when running
  createEffect(() => {
    if (props.isRunning) {
      setIsPulsing(true);
      const interval = setInterval(() => {
        setIsPulsing(p => !p);
      }, 1000);
      onCleanup(() => clearInterval(interval));
    } else {
      setIsPulsing(false);
    }
  });

  // When docked, the parent layout renders this component outside the scroll
  // container (between the activity timeline and InstructionsCard). No special
  // positioning needed — the layout handles placement.
  const dockedClasses = () => 'relative';

  return (
    <div
      class={`
        group
        ${dockedClasses()}
      `}
      data-testid="hero-card"
      data-is-docked={props.isDocked ?? false}
      data-is-running={props.isRunning}
    >
      {/* Hero wrapper with accent styling */}
      <div
        class={`
          relative
          rounded-xl
          transition-all duration-200
          ${
            props.isRunning
              ? 'ring-2 ring-cyan-400/50 shadow-lg shadow-cyan-500/20'
              : 'ring-1 ring-cyan-400/30'
          }
          ${isPulsing() ? 'ring-cyan-400/70' : ''}
        `}
      >
        {/* Hero top bar: badge left, controls right */}
        <div class="absolute -top-3 left-4 right-4 z-10 flex items-center justify-between">
          {/* Badge with elapsed time */}
          <div
            class={`
              inline-flex items-center gap-2
              px-3 py-1 rounded-full
              bg-surface-overlay border border-cyan-400/50
              text-sm font-medium
            `}
            data-testid="hero-badge"
          >
            {/* Status indicator */}
            <span
              class={`
                w-2 h-2 rounded-full
                ${props.isRunning ? 'bg-cyan-400 animate-pulse' : 'bg-green-400'}
              `}
              aria-hidden="true"
            />

            {/* Label */}
            <span class="text-brand-primary">{props.isRunning ? 'Active' : 'Completed'}</span>

            {/* Elapsed time */}
            <span class="font-mono text-heading" data-testid="elapsed-time">
              {formatElapsedTime(props.elapsedMs)}
            </span>
          </div>

          {/* Control buttons */}
          <div class="flex items-center gap-2">
            {/* Stop button (only when running) */}
            <Show when={props.isRunning && props.onStop}>
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onStop?.();
                }}
                class={`
                inline-flex items-center gap-1.5
                px-3 py-1 rounded-full
                bg-red-500/20 border border-red-500/50
                text-sm font-medium text-red-400
                hover:bg-red-500/30 hover:border-red-500/70
                transition-colors duration-200
              `}
                title="Stop running action"
                aria-label="Stop running action"
                data-testid="hero-stop-button"
              >
                <svg class="w-3 h-3" fill="currentColor" viewBox="0 0 24 24">
                  <rect x="6" y="6" width="12" height="12" rx="1" />
                </svg>
                <span>Stop</span>
              </button>
            </Show>

            {/* Undock button (only when docked) */}
            <Show when={props.isDocked && props.onUndock}>
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onUndock?.();
                }}
                class={`
                inline-flex items-center gap-1.5
                px-3 py-1 rounded-full
                bg-surface-hover border border-default
                text-sm font-medium text-primary
                hover:bg-surface-hover hover:border-default
                transition-colors duration-200
              `}
                title="Return to position in timeline"
                aria-label="Return to position in timeline"
                data-testid="hero-undock-button"
              >
                <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M5 10l7-7m0 0l7 7m-7-7v18"
                  />
                </svg>
                <span>Jump</span>
              </button>
            </Show>
          </div>
        </div>

        {/* Card content */}
        {/* Suppress inner card border — the HeroCard ring provides the visual boundary */}
        <div class="pt-2 [&>*]:border-transparent">{props.children}</div>

        {/* Bottom accent line */}
        <div
          class={`
            absolute bottom-0 left-0 right-0 h-0.5
            bg-gradient-to-r from-transparent via-cyan-400/50 to-transparent
            ${props.isRunning ? 'opacity-100' : 'opacity-50'}
          `}
          aria-hidden="true"
        />
      </div>

      {/* Docked indicator overlay */}
      <Show when={props.isDocked}>
        <div
          class={`
            absolute inset-0 -z-10
            bg-surface-page/80 backdrop-blur-sm
            rounded-xl
          `}
          aria-hidden="true"
        />
      </Show>
    </div>
  );
};

// =============================================================================
// Exports
// =============================================================================

export default HeroCard;
