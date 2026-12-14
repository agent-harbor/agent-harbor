/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BranchInsertionPoint -- Click-to-branch hover indicator between activity cards.
 *
 * This component provides a visual indicator that appears when hovering between
 * activity cards, allowing users to "branch" the session from that point.
 *
 * Features:
 * - Subtle hover indicator showing branch point
 * - Click action triggers fork/branch at that position
 * - Animated appearance with fade-in effect
 * - Accessible with keyboard support
 * - Once chosen, the host places the Instructions Card at the point (the
 *   inline fork composer, TDP-AREQ7): the point itself draws nothing then
 *
 * **M14 Implementation**: Click-to-branch hover indicators for WebUI.
 *
 * **Design Guidelines**:
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Subtle appearance that doesn't distract from main content
 * - Animations: 0.2s for interactions, 0.7s for fades
 */

import { createSignal, Show, type JSX } from 'solid-js';

import { format, t } from '../../l10n';

/**
 * "Fork here": the action that starts a session from a point of the timeline,
 * shared by this indicator and the activity strip's popup and menu.
 */
export const forkHereLabel = (): string => format(t`Fork here`);

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the BranchInsertionPoint component.
 */
export interface BranchInsertionPointProps {
  /** Index position in the timeline where this insertion point is located */
  position: number;
  /** Callback when the branch point is clicked */
  onBranch: (position: number) => void;
  /** Whether branching is disabled (e.g., during processing) */
  disabled?: boolean;
  /** Whether to show the indicator persistently (for testing/demo) */
  alwaysVisible?: boolean;
}

// =============================================================================
// Component
// =============================================================================

/**
 * BranchInsertionPoint component for click-to-branch functionality.
 *
 * Displays a subtle indicator between activity cards that allows users
 * to create a branch/fork from that point in the timeline.
 *
 * Features:
 * - Hover-activated appearance
 * - Click to trigger branch action
 * - Keyboard accessible (Enter/Space)
 * - Visual feedback on interaction
 */
export function BranchInsertionPoint(props: BranchInsertionPointProps): JSX.Element {
  const [isHovered, setIsHovered] = createSignal(false);
  const [isFocused, setIsFocused] = createSignal(false);
  const [isClicking, setIsClicking] = createSignal(false);

  // Show indicator when hovered, focused, or always visible
  const showIndicator = () => props.alwaysVisible || isHovered() || isFocused();

  const forkLabel = () => {
    const position = props.position;
    return format(
      t({
        comment: 'position: the index of the point in the timeline',
      })`Fork from position ${position}`,
    );
  };

  // Handle click action
  const handleClick = () => {
    if (props.disabled) return;

    setIsClicking(true);
    props.onBranch(props.position);

    // Reset clicking state after animation
    setTimeout(() => setIsClicking(false), 300);
  };

  // Handle keyboard activation
  const handleKeyDown = (e: KeyboardEvent) => {
    if (props.disabled) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      handleClick();
    }
  };

  return (
    <div
      class="relative h-0 z-20 group"
      onMouseEnter={() => !props.disabled && setIsHovered(true)}
      onMouseLeave={() => setIsHovered(false)}
      data-testid="branch-insertion-point"
      data-position={props.position}
    >
      {/* Hover detection zone - larger than visual indicator */}
      <div
        class="pointer-events-none absolute inset-x-0 -top-2 -bottom-2 z-10"
        aria-hidden="true"
      />

      {/* Branch indicator */}
      <Show when={showIndicator()}>
        <button
          onClick={handleClick}
          onFocus={() => setIsFocused(true)}
          onBlur={() => setIsFocused(false)}
          onKeyDown={handleKeyDown}
          disabled={props.disabled}
          class={`
            absolute inset-x-0 top-1/2 z-20 -translate-y-1/2
            flex items-center justify-center
            h-8 rounded-lg
            transition-all duration-base
            ${props.disabled ? 'cursor-not-allowed opacity-50' : 'cursor-pointer'}
            ${isClicking() ? 'scale-95' : 'hover:scale-[1.02]'}
            focus:outline-none focus-ring focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
          `}
          aria-label={forkLabel()}
          data-testid="branch-insertion-button"
        >
          {/* Background line */}
          <div
            class={`
              absolute inset-x-4 h-px
              transition-all duration-slow
              ${
                showIndicator()
                  ? 'bg-gradient-to-r from-transparent via-brand-primary/50 to-transparent'
                  : 'bg-transparent'
              }
            `}
            aria-hidden="true"
          />

          {/* Center indicator */}
          <div
            class={`
              flex items-center gap-2
              px-3 py-1 rounded-full
              transition-all duration-slow
              ${showIndicator() ? 'opacity-100 translate-y-0' : 'opacity-0 translate-y-1'}
              ${
                props.disabled
                  ? 'bg-surface-hover/80 border-bdr'
                  : 'bg-surface-overlay/90 border-brand-primary/30 hover:border-brand-primary/50 hover:bg-surface-hover/90'
              }
              border
              backdrop-blur-sm
              shadow-lg shadow-black/20
            `}
            data-testid="branch-indicator-content"
          >
            {/* Branch icon */}
            <svg
              class={`
                w-3.5 h-3.5
                transition-colors duration-base
                ${props.disabled ? 'text-muted' : 'text-brand'}
              `}
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M8 7h12m0 0l-4-4m4 4l-4 4m0 6H4m0 0l4 4m-4-4l4-4"
              />
            </svg>

            {/* Label */}
            <span
              class={`
                text-xs font-medium whitespace-nowrap
                transition-colors duration-base
                ${props.disabled ? 'text-muted' : 'text-brand'}
              `}
            >
              {forkHereLabel()}
            </span>

            {/* Plus icon */}
            <svg
              class={`
                w-3 h-3
                transition-all duration-base
                ${props.disabled ? 'text-muted' : 'text-brand/70 group-hover:text-brand-hover'}
              `}
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M12 4v16m8-8H4"
              />
            </svg>
          </div>

          {/* Glow effect on hover */}
          <Show when={!props.disabled && showIndicator()}>
            <div
              class={`
                absolute inset-x-8 top-1/2 -translate-y-1/2
                h-6 rounded-full
                bg-brand-primary/10 blur-xl
                transition-opacity duration-slow
                ${isHovered() ? 'opacity-100' : 'opacity-0'}
              `}
              aria-hidden="true"
            />
          </Show>
        </button>
      </Show>

      {/* Minimal line shown when not hovered (subtle hint) */}
      <Show when={!showIndicator()}>
        <div
          class="absolute inset-x-8 top-1/2 -translate-y-1/2 h-px bg-surface-hover/50 opacity-0 group-hover:opacity-100 transition-opacity duration-slow"
          aria-hidden="true"
        />
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default BranchInsertionPoint;
