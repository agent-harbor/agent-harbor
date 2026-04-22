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

import { Show, type JSX, type ParentComponent } from 'solid-js';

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
      {/* Hero wrapper — minimal left accent */}
      <div
        class={`
          relative
          transition-all duration-200
          ${props.isRunning ? 'border-l-2 border-l-cyan-400/70' : 'border-l-2 border-l-cyan-400/30'}
        `}
      >
        {/* Inline status bar with background strip */}
        <div class="flex items-center justify-between px-3 py-2 bg-surface-hover/40">
          {/* Status + elapsed time */}
          <div class="flex items-center gap-2 text-xs" data-testid="hero-badge">
            <span
              class={`w-1.5 h-1.5 rounded-full ${props.isRunning ? 'bg-cyan-400 animate-pulse' : 'bg-green-400'}`}
              aria-hidden="true"
            />
            <span class="text-muted uppercase tracking-wide font-bold text-[10px]">
              {props.isRunning ? 'Active' : 'Completed'}
            </span>
            <span class="font-mono text-secondary" data-testid="elapsed-time">
              {formatElapsedTime(props.elapsedMs)}
            </span>
          </div>

          {/* Controls */}
          <div class="flex items-center gap-2">
            <Show when={props.isRunning && props.onStop}>
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onStop?.();
                }}
                class="text-[10px] font-bold text-red-400 hover:text-red-300 uppercase tracking-wide transition-colors cursor-pointer"
                title="Stop running action"
                data-testid="hero-stop-button"
              >
                Stop
              </button>
            </Show>

            <Show when={props.isDocked && props.onUndock}>
              <button
                onClick={e => {
                  e.stopPropagation();
                  props.onUndock?.();
                }}
                class="text-[10px] font-bold text-secondary hover:text-primary uppercase tracking-wide transition-colors cursor-pointer"
                title="Return to position in timeline"
                data-testid="hero-undock-button"
              >
                Jump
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
