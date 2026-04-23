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
  return (
    <div
      class="group relative"
      data-testid="hero-card"
      data-is-docked={props.isDocked ?? false}
      data-is-running={props.isRunning}
    >
      {/* Hero wrapper — minimal left accent, no status bar */}
      <div
        class={`
          relative
          transition-all duration-200
          ${props.isRunning ? 'border-l-2 border-l-cyan-400/70' : 'border-l-2 border-l-cyan-400/30'}
        `}
      >
        {/* Card content — elapsed time injected into the inner card's hover area via CSS */}
        <div class="[&>*]:border-transparent">{props.children}</div>

        {/* Elapsed time + controls — shown on hover in top-right area */}
        <div
          class="absolute top-0 right-0 flex items-center gap-2 px-3 pt-2 opacity-0 group-hover:opacity-100 transition-opacity duration-150 z-10"
          data-testid="hero-controls"
        >
          <span class="font-mono text-[10px] text-muted" data-testid="elapsed-time">
            {formatElapsedTime(props.elapsedMs)}
          </span>

          <Show when={props.isRunning && props.onStop}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onStop?.();
              }}
              class="text-[10px] font-bold text-muted hover:text-red-400 uppercase tracking-wide transition-colors cursor-pointer"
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
    </div>
  );
};

// =============================================================================
// Exports
// =============================================================================

export default HeroCard;
