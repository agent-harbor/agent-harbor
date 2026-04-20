/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ActivityCard -- Generic card wrapper with header/body/control box structure.
 *
 * This component provides the base card layout for all activity cards in the
 * timeline. It includes:
 * - Floating title box on top-left (card type label)
 * - Control box on top-right (copy, expand, timestamp)
 * - Card body area for content
 * - Dimmed styling for forked events
 *
 * **M0.6 Implementation**: Base card component for activity timeline.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Borders: #1f2937 (gray-800)
 * - Text Primary: #ffffff
 * - Text Secondary: #d1d5db (gray-300)
 * - Cards: bg-surface-overlay, border border-default, rounded-lg
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, type JSX, type ParentComponent } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Activity card types that determine the card's visual appearance.
 */
export type ActivityCardTypeLabel =
  | 'thought'
  | 'ran'
  | 'edited'
  | 'read'
  | 'deleted'
  | 'plan'
  | 'user'
  | 'completed'
  | 'feedback'
  | 'sub-agent'
  | 'delegation'
  | 'orchestration';

/**
 * Props for the ActivityCard component.
 */
export interface ActivityCardProps {
  /** Type of the card (determines title styling) */
  type: ActivityCardTypeLabel;
  /** Title text shown in the floating title box */
  title: string;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
  /** Children content for the card body */
  children: JSX.Element;
  /** Callback when copy button is clicked */
  onCopy?: () => void;
  /** Callback when expand button is clicked */
  onExpand?: () => void;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Gets the icon for a card type.
 *
 * @param type - The card type
 * @returns Icon string for the card type
 */
function getCardIcon(type: ActivityCardTypeLabel): string {
  const icons: Record<ActivityCardTypeLabel, string> = {
    thought: '💭',
    ran: '▶',
    edited: '✏️',
    read: '📖',
    deleted: '🗑️',
    plan: '📋',
    user: '👤',
    completed: '✅',
    feedback: '💬',
    'sub-agent': '🤖',
    delegation: '📡',
    orchestration: '🎯',
  };
  return icons[type] ?? '📝';
}

/**
 * Gets the accent color class for a card type.
 *
 * @param type - The card type
 * @returns Tailwind color class for the card type accent
 */
function getCardAccentColor(type: ActivityCardTypeLabel): string {
  const colors: Record<ActivityCardTypeLabel, string> = {
    thought: 'text-purple-400 border-purple-400/30',
    ran: 'text-cyan-400 border-cyan-400/30',
    edited: 'text-green-400 border-green-400/30',
    read: 'text-blue-400 border-blue-400/30',
    deleted: 'text-red-400 border-red-400/30',
    plan: 'text-yellow-400 border-yellow-400/30',
    user: 'text-orange-400 border-orange-400/30',
    completed: 'text-emerald-400 border-emerald-400/30',
    feedback: 'text-teal-400 border-teal-400/30',
    'sub-agent': 'text-indigo-400 border-indigo-400/30',
    delegation: 'text-teal-400 border-teal-400/30',
    orchestration: 'text-amber-400 border-amber-400/30',
  };
  return colors[type] ?? 'text-secondary border-gray-400/30';
}

/**
 * Gets the background glow color for a card type.
 *
 * @param type - The card type
 * @returns Tailwind background class for subtle glow effect
 */
function getCardGlowColor(type: ActivityCardTypeLabel): string {
  const colors: Record<ActivityCardTypeLabel, string> = {
    thought: 'hover:shadow-purple-500/10',
    ran: 'hover:shadow-cyan-500/10',
    edited: 'hover:shadow-green-500/10',
    read: 'hover:shadow-blue-500/10',
    deleted: 'hover:shadow-red-500/10',
    plan: 'hover:shadow-yellow-500/10',
    user: 'hover:shadow-orange-500/10',
    completed: 'hover:shadow-emerald-500/10',
    feedback: 'hover:shadow-teal-500/10',
    'sub-agent': 'hover:shadow-indigo-500/10',
    delegation: 'hover:shadow-teal-500/10',
    orchestration: 'hover:shadow-amber-500/10',
  };
  return colors[type] ?? 'hover:shadow-gray-500/10';
}

// =============================================================================
// Component
// =============================================================================

/**
 * Generic activity card wrapper component.
 *
 * Provides a consistent card layout with:
 * - Floating title box with icon and label
 * - Control buttons (copy, expand, timestamp)
 * - Body area for card-specific content
 * - Dimmed styling for forked events
 */
export const ActivityCard: ParentComponent<ActivityCardProps> = props => {
  const [isCopied, setIsCopied] = createSignal(false);
  const [isExpanded, setIsExpanded] = createSignal(false);

  // Handle copy action with feedback
  const handleCopy = () => {
    if (props.onCopy) {
      props.onCopy();
      setIsCopied(true);
      setTimeout(() => setIsCopied(false), 1500);
    }
  };

  // Handle expand toggle
  const handleExpand = () => {
    setIsExpanded(!isExpanded());
    props.onExpand?.();
  };

  const accentColor = () => getCardAccentColor(props.type);
  const glowColor = () => getCardGlowColor(props.type);
  const icon = () => getCardIcon(props.type);

  return (
    <article
      class={`
        relative
        bg-surface-overlay border border-default rounded-lg
        transition-all duration-200
        hover:border-default hover:shadow-lg
        ${glowColor()}
        ${props.isDimmed ? 'opacity-50 grayscale-[30%]' : ''}
      `}
      classList={{
        'ring-1 ring-default': isExpanded(),
      }}
      data-testid="activity-card"
      data-card-type={props.type}
      aria-label={`${props.type} activity card: ${props.title}`}
    >
      {/* Header with floating title and controls */}
      <header class="flex items-start justify-between p-3 pb-2">
        {/* Floating title box */}
        <div
          class={`
            inline-flex items-center gap-1.5
            px-2 py-1 rounded-md
            bg-surface-hover/80 border
            text-xs font-medium
            ${accentColor()}
          `}
          data-testid="card-title-box"
        >
          <span aria-hidden="true">{icon()}</span>
          <span class="capitalize">{props.type}</span>
        </div>

        {/* Control box */}
        <div class="flex items-center gap-2" data-testid="card-control-box">
          {/* Copy button */}
          <Show when={props.onCopy}>
            <button
              onClick={e => {
                e.stopPropagation();
                handleCopy();
              }}
              class={`
                p-1 rounded
                text-muted hover:text-primary
                hover:bg-surface-hover
                transition-colors duration-200
              `}
              title={isCopied() ? 'Copied!' : 'Copy content'}
              aria-label={isCopied() ? 'Content copied' : 'Copy content'}
              data-testid="card-copy-button"
            >
              <Show
                when={!isCopied()}
                fallback={
                  <svg
                    class="w-4 h-4 text-green-400"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M5 13l4 4L19 7"
                    />
                  </svg>
                }
              >
                <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                  />
                </svg>
              </Show>
            </button>
          </Show>

          {/* Expand button */}
          <Show when={props.onExpand}>
            <button
              onClick={e => {
                e.stopPropagation();
                handleExpand();
              }}
              class={`
                p-1 rounded
                text-muted hover:text-primary
                hover:bg-surface-hover
                transition-colors duration-200
              `}
              title={isExpanded() ? 'Collapse' : 'Expand'}
              aria-label={isExpanded() ? 'Collapse card' : 'Expand card'}
              aria-expanded={isExpanded()}
              data-testid="card-expand-button"
            >
              <svg
                class={`w-4 h-4 transition-transform duration-200 ${isExpanded() ? 'rotate-180' : ''}`}
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </button>
          </Show>

          {/* Timestamp */}
          <time class="text-xs text-muted font-mono" data-testid="card-timestamp">
            {props.timestamp}
          </time>
        </div>
      </header>

      {/* Card title */}
      <div class="px-3 pb-2">
        <h4
          class="text-sm font-medium text-heading truncate"
          title={props.title}
          data-testid="card-title"
        >
          {props.title}
        </h4>
      </div>

      {/* Card body */}
      <div
        class="px-3 pb-3"
        classList={{
          'max-h-96 overflow-hidden': !isExpanded(),
        }}
        data-testid="card-body"
      >
        {props.children}
      </div>

      {/* Dimmed overlay indicator */}
      <Show when={props.isDimmed}>
        <div
          class={`
            absolute top-2 left-2
            px-1.5 py-0.5 rounded
            bg-surface-hover/90 border border-default
            text-[10px] text-muted
          `}
          data-testid="dimmed-indicator"
        >
          Forked
        </div>
      </Show>
    </article>
  );
};

// =============================================================================
// Exports
// =============================================================================

export default ActivityCard;
