/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tooltip -- Reusable tooltip component with intelligent positioning.
 *
 * Features:
 * - Appears on hover with configurable delay
 * - Positions intelligently (above/below/left/right) based on available space
 * - Supports multi-line content
 * - Accessible with proper ARIA attributes
 * - Follows Agent Harbor design system
 *
 * **M14 Implementation**: Advanced tooltip system for output size details.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background: bg-gray-800 for tooltip background
 * - Border: border-gray-700
 * - Text: text-gray-200
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s fade for show/hide
 */

import {
  createSignal,
  createEffect,
  onCleanup,
  Show,
  type JSX,
  type ParentComponent,
} from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Tooltip position relative to the trigger element.
 */
export type TooltipPosition = 'top' | 'bottom' | 'left' | 'right' | 'auto';

/**
 * Props for the Tooltip component.
 */
export interface TooltipProps {
  /** The tooltip content to display */
  content: string | JSX.Element;
  /** Preferred position (default: 'auto') */
  position?: TooltipPosition;
  /** Delay before showing tooltip in ms (default: 200) */
  delay?: number;
  /** Whether the tooltip is disabled */
  disabled?: boolean;
  /** Additional class for the tooltip popup */
  tooltipClass?: string;
  /** Maximum width for the tooltip (default: '250px') */
  maxWidth?: string;
}

// =============================================================================
// Constants
// =============================================================================

/** Default delay before showing tooltip */
const DEFAULT_DELAY = 200;

/** Default max width for tooltip */
const DEFAULT_MAX_WIDTH = '250px';

/** Gap between trigger and tooltip */
const TOOLTIP_GAP = 8;

/** Viewport margin to prevent edge overflow */
const VIEWPORT_MARGIN = 8;

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Calculates the optimal position for the tooltip based on available space.
 *
 * @param triggerRect - Bounding rect of the trigger element
 * @param tooltipRect - Bounding rect of the tooltip element
 * @param preferredPosition - User's preferred position
 * @returns The optimal position for the tooltip
 */
function calculateOptimalPosition(
  triggerRect: DOMRect,
  tooltipRect: DOMRect,
  preferredPosition: TooltipPosition,
): TooltipPosition {
  if (preferredPosition !== 'auto') {
    return preferredPosition;
  }

  const viewportWidth = window.innerWidth;
  const viewportHeight = window.innerHeight;

  // Calculate available space in each direction
  const spaceAbove = triggerRect.top - VIEWPORT_MARGIN;
  const spaceBelow = viewportHeight - triggerRect.bottom - VIEWPORT_MARGIN;
  const spaceLeft = triggerRect.left - VIEWPORT_MARGIN;
  const spaceRight = viewportWidth - triggerRect.right - VIEWPORT_MARGIN;

  // Check if tooltip fits in each position
  const fitsAbove = spaceAbove >= tooltipRect.height + TOOLTIP_GAP;
  const fitsBelow = spaceBelow >= tooltipRect.height + TOOLTIP_GAP;
  const fitsLeft = spaceLeft >= tooltipRect.width + TOOLTIP_GAP;
  const fitsRight = spaceRight >= tooltipRect.width + TOOLTIP_GAP;

  // Prefer top, then bottom, then right, then left
  if (fitsAbove) return 'top';
  if (fitsBelow) return 'bottom';
  if (fitsRight) return 'right';
  if (fitsLeft) return 'left';

  // Default to top if nothing fits well
  return 'top';
}

/**
 * Calculates the tooltip position coordinates.
 *
 * @param triggerRect - Bounding rect of the trigger element
 * @param tooltipRect - Bounding rect of the tooltip element
 * @param position - The position to use
 * @returns The top and left coordinates for the tooltip
 */
function calculateTooltipCoordinates(
  triggerRect: DOMRect,
  tooltipRect: DOMRect,
  position: TooltipPosition,
): { top: number; left: number } {
  const viewportWidth = window.innerWidth;
  const viewportHeight = window.innerHeight;

  let top = 0;
  let left = 0;

  switch (position) {
    case 'top':
      top = triggerRect.top - tooltipRect.height - TOOLTIP_GAP;
      left = triggerRect.left + triggerRect.width / 2 - tooltipRect.width / 2;
      break;
    case 'bottom':
      top = triggerRect.bottom + TOOLTIP_GAP;
      left = triggerRect.left + triggerRect.width / 2 - tooltipRect.width / 2;
      break;
    case 'left':
      top = triggerRect.top + triggerRect.height / 2 - tooltipRect.height / 2;
      left = triggerRect.left - tooltipRect.width - TOOLTIP_GAP;
      break;
    case 'right':
      top = triggerRect.top + triggerRect.height / 2 - tooltipRect.height / 2;
      left = triggerRect.right + TOOLTIP_GAP;
      break;
    default:
      // For 'auto', use 'top' as fallback
      top = triggerRect.top - tooltipRect.height - TOOLTIP_GAP;
      left = triggerRect.left + triggerRect.width / 2 - tooltipRect.width / 2;
  }

  // Clamp to viewport bounds
  left = Math.max(VIEWPORT_MARGIN, Math.min(left, viewportWidth - tooltipRect.width - VIEWPORT_MARGIN));
  top = Math.max(VIEWPORT_MARGIN, Math.min(top, viewportHeight - tooltipRect.height - VIEWPORT_MARGIN));

  return { top, left };
}

/**
 * Gets the arrow class based on position.
 *
 * @param position - The tooltip position
 * @returns CSS classes for the arrow
 */
function getArrowClass(position: TooltipPosition): string {
  switch (position) {
    case 'top':
      return 'bottom-0 left-1/2 -translate-x-1/2 translate-y-full border-t-gray-800 border-x-transparent border-b-transparent';
    case 'bottom':
      return 'top-0 left-1/2 -translate-x-1/2 -translate-y-full border-b-gray-800 border-x-transparent border-t-transparent';
    case 'left':
      return 'right-0 top-1/2 translate-x-full -translate-y-1/2 border-l-gray-800 border-y-transparent border-r-transparent';
    case 'right':
      return 'left-0 top-1/2 -translate-x-full -translate-y-1/2 border-r-gray-800 border-y-transparent border-l-transparent';
    default:
      return 'bottom-0 left-1/2 -translate-x-1/2 translate-y-full border-t-gray-800 border-x-transparent border-b-transparent';
  }
}

// =============================================================================
// Component
// =============================================================================

/**
 * Tooltip component for displaying additional information on hover.
 *
 * Features:
 * - Intelligent positioning based on viewport space
 * - Configurable delay before showing
 * - Accessible with ARIA attributes
 * - Follows Agent Harbor design system
 */
export const Tooltip: ParentComponent<TooltipProps> = (props) => {
  const [isVisible, setIsVisible] = createSignal(false);
  const [position, setPosition] = createSignal<TooltipPosition>('top');
  const [coords, setCoords] = createSignal({ top: 0, left: 0 });

  let triggerRef: HTMLDivElement | undefined;
  let tooltipRef: HTMLDivElement | undefined;
  let showTimeoutId: ReturnType<typeof setTimeout> | undefined;
  let hideTimeoutId: ReturnType<typeof setTimeout> | undefined;

  const delay = () => props.delay ?? DEFAULT_DELAY;
  const maxWidth = () => props.maxWidth ?? DEFAULT_MAX_WIDTH;
  const preferredPosition = () => props.position ?? 'auto';

  // Update tooltip position when visible
  createEffect(() => {
    if (isVisible() && triggerRef && tooltipRef) {
      const triggerRect = triggerRef.getBoundingClientRect();
      const tooltipRect = tooltipRef.getBoundingClientRect();

      const optimalPosition = calculateOptimalPosition(
        triggerRect,
        tooltipRect,
        preferredPosition(),
      );
      setPosition(optimalPosition);

      const newCoords = calculateTooltipCoordinates(
        triggerRect,
        tooltipRect,
        optimalPosition,
      );
      setCoords(newCoords);
    }
  });

  // Handle mouse enter
  const handleMouseEnter = () => {
    if (props.disabled) return;

    // Clear any pending hide
    if (hideTimeoutId) {
      clearTimeout(hideTimeoutId);
      hideTimeoutId = undefined;
    }

    // Show after delay
    showTimeoutId = setTimeout(() => {
      setIsVisible(true);
    }, delay());
  };

  // Handle mouse leave
  const handleMouseLeave = () => {
    // Clear any pending show
    if (showTimeoutId) {
      clearTimeout(showTimeoutId);
      showTimeoutId = undefined;
    }

    // Hide immediately
    hideTimeoutId = setTimeout(() => {
      setIsVisible(false);
    }, 50);
  };

  // Handle focus events for accessibility
  const handleFocus = () => {
    if (!props.disabled) {
      setIsVisible(true);
    }
  };

  const handleBlur = () => {
    setIsVisible(false);
  };

  // Clean up timeouts on unmount
  onCleanup(() => {
    if (showTimeoutId) clearTimeout(showTimeoutId);
    if (hideTimeoutId) clearTimeout(hideTimeoutId);
  });

  // Generate unique ID for accessibility
  const tooltipId = `tooltip-${Math.random().toString(36).slice(2, 9)}`;

  return (
    <div
      ref={triggerRef}
      class="relative inline-flex"
      onMouseEnter={handleMouseEnter}
      onMouseLeave={handleMouseLeave}
      onFocus={handleFocus}
      onBlur={handleBlur}
      data-testid="tooltip-trigger"
    >
      {/* Trigger content */}
      <span aria-describedby={isVisible() ? tooltipId : undefined}>
        {props.children}
      </span>

      {/* Tooltip popup - rendered in a portal would be better for z-index, but keeping simple */}
      <Show when={isVisible() && !props.disabled}>
        <div
          ref={tooltipRef}
          id={tooltipId}
          role="tooltip"
          class={`
            fixed z-50
            px-3 py-2 rounded-lg
            bg-gray-800 border border-gray-700
            text-sm text-gray-200
            shadow-lg shadow-black/30
            animate-in fade-in duration-200
            pointer-events-none
            ${props.tooltipClass ?? ''}
          `}
          style={{
            top: `${coords().top}px`,
            left: `${coords().left}px`,
            'max-width': maxWidth(),
          }}
          data-testid="tooltip-popup"
          data-position={position()}
        >
          {/* Arrow */}
          <div
            class={`
              absolute w-0 h-0
              border-4
              ${getArrowClass(position())}
            `}
            aria-hidden="true"
          />

          {/* Content */}
          <div class="relative z-10" data-testid="tooltip-content">
            {props.content}
          </div>
        </div>
      </Show>
    </div>
  );
};

// =============================================================================
// Exports
// =============================================================================

export default Tooltip;
