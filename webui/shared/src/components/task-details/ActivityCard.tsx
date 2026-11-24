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
 * - Cards: bg-surface-overlay, border border-bdr, rounded-lg
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, type JSX, type ParentComponent } from 'solid-js';

import { AVATAR_DISC_CLASS, avatarDiscStyle } from './AgentAvatar.js';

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
  | 'agent-question'
  | 'sub-agent'
  | 'delegation'
  | 'orchestration'
  | 'llm-request'
  | 'started';

/**
 * Props for the ActivityCard component.
 */
export interface ActivityCardProps {
  /** Type of the card (determines title styling) */
  type: ActivityCardTypeLabel;
  /** Title text shown in the floating title box */
  title?: string;
  /**
   * The body already shows the title (a command card's `$ …` line), so the
   * header leaves it out and the fact is shown once (AFP-AREQ3b). The title
   * still names the card for assistive technology.
   */
  titleInBody?: boolean;
  /** Sender name displayed as the primary label (e.g., "You", "Opus 4.7", "Alice") */
  senderName?: string | undefined;
  /** The sender's tooltip: the full model id behind a model's name. */
  senderTitle?: string | undefined;
  /** The action label's tooltip (the full model id when the label names a model). */
  actionTitle?: string | undefined;
  /** Short action label shown after sender name (e.g., "thinking", "edited 3 files") */
  actionLabel?: string | undefined;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
  /** Index in the timeline (used for alternating backgrounds) */
  index?: number | undefined;
  /** Children content for the card body */
  children: JSX.Element;
  /** Callback when copy button is clicked */
  onCopy?: () => void;
  /** Callback when expand button is clicked */
  onExpand?: ((expanded: boolean) => void) | undefined;
  /** Classes applied to the body while the card is collapsed */
  collapsedBodyClass?: string | undefined;
  /** More of the header after the action label, e.g. a link to the fork that served a turn. */
  meta?: JSX.Element;
}

// =============================================================================
// Shared Style Constants
// =============================================================================

/** Tailwind class for subtle file-list separators (used by ReadCard and EditedCard). */
export const FILE_LIST_SEPARATOR = 'border-b border-white/[0.1] last:border-b-0';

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
    'agent-question': '⚠',
    'sub-agent': '🤖',
    delegation: '📡',
    orchestration: '🎯',
    'llm-request': '🔮',
    started: '⚑',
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
    // Blocked treatment: the agent is STOPPED on this question (amber/red),
    // visually distinct from an async feedback card (teal).
    'agent-question': 'text-amber-400 border-amber-500/40',
    'sub-agent': 'text-indigo-400 border-indigo-400/30',
    delegation: 'text-teal-400 border-teal-400/30',
    orchestration: 'text-amber-400 border-amber-400/30',
    'llm-request': 'text-sky-400 border-sky-400/30',
    started: 'text-brand border-brand/30',
  };
  return colors[type] ?? 'text-secondary border-gray-400/30';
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
    const expanded = !isExpanded();
    setIsExpanded(expanded);
    props.onExpand?.(expanded);
  };

  const accentColor = () => getCardAccentColor(props.type);
  const icon = () => getCardIcon(props.type);

  // Alternating backgrounds for visual rhythm
  const bgClass = () => ((props.index ?? 0) % 2 === 0 ? 'bg-surface-hover/20' : '');

  return (
    <article
      class={`
        relative group/card
        ${bgClass()}
        transition-colors duration-150
        ${props.isDimmed ? 'opacity-50 grayscale-[30%]' : ''}
      `}
      data-testid="activity-card"
      data-card-type={props.type}
      aria-label={`${props.type} activity card: ${props.title}`}
    >
      {/* Chat-style header: avatar + sender name + action label left, controls right */}
      <header class="flex items-start justify-between gap-2 px-3 pt-2 pb-1">
        <div class="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
          {/* Avatar */}
          <Show when={props.senderName}>
            {/* The one avatar disc (AgentAvatar's): the operator in the
                user colour, an agent in the brand colour. */}
            <span
              class={AVATAR_DISC_CLASS}
              style={avatarDiscStyle(
                props.type === 'user' ? 'var(--color-orange-400)' : 'var(--brand-primary)',
                'xs',
              )}
              aria-hidden="true"
            >
              {props.senderName!.charAt(0).toUpperCase()}
            </span>
          </Show>

          <Show
            when={props.senderName}
            fallback={
              <>
                <span
                  class={`text-[10px] font-bold uppercase tracking-wider whitespace-nowrap flex-shrink-0 ${accentColor().split(' ')[0]}`}
                >
                  {icon()} {props.type}
                </span>
                <Show when={props.title && !props.titleInBody}>
                  <span class="text-muted text-[10px]">·</span>
                  <h4
                    class="text-xs text-secondary truncate"
                    title={props.title}
                    data-testid="card-title"
                  >
                    {props.title}
                  </h4>
                </Show>
              </>
            }
          >
            <span
              class="min-w-0 text-xs font-semibold text-primary break-words"
              data-testid="card-sender"
              title={props.senderTitle}
            >
              {props.senderName}
            </span>
            <Show when={props.actionLabel && !props.titleInBody}>
              <span class="text-muted/50 text-[10px]">·</span>
              <span class="min-w-0 text-[10px] text-muted/50 break-words" title={props.actionTitle}>
                {props.actionLabel}
              </span>
            </Show>
            <Show when={props.meta}>
              <span class="min-w-0 text-[10px] text-muted">{props.meta}</span>
            </Show>
          </Show>
        </div>

        {/* Controls — visible on hover */}
        <div
          class="flex flex-shrink-0 items-center gap-1.5 opacity-70 transition-opacity duration-150 sm:opacity-0 sm:group-hover/card:opacity-100"
          data-testid="card-control-box"
        >
          <Show when={props.onCopy}>
            <button
              onClick={e => {
                e.stopPropagation();
                handleCopy();
              }}
              class="p-0.5 rounded text-muted hover:text-primary transition-colors"
              title={isCopied() ? 'Copied!' : 'Copy'}
              aria-label={isCopied() ? 'Activity content copied' : 'Copy activity content'}
              data-testid="card-copy-button"
            >
              <svg
                class="w-3.5 h-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                />
              </svg>
            </button>
          </Show>
          <Show when={props.onExpand}>
            <button
              onClick={e => {
                e.stopPropagation();
                handleExpand();
              }}
              class="p-0.5 rounded text-muted hover:text-primary transition-colors"
              title={isExpanded() ? 'Collapse' : 'Expand'}
              aria-label={isExpanded() ? 'Collapse activity content' : 'Expand activity content'}
              aria-expanded={isExpanded()}
              data-testid="card-expand-button"
            >
              <svg
                class={`w-3.5 h-3.5 transition-transform duration-200 ${isExpanded() ? 'rotate-180' : ''}`}
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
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
          <time class="text-[10px] text-muted font-mono" data-testid="card-timestamp">
            {props.timestamp}
          </time>
        </div>
      </header>

      {/* Card body — tight padding, content-focused */}
      <div
        class={`min-w-0 px-3 pb-3 ${!isExpanded() ? (props.collapsedBodyClass ?? 'max-h-96 overflow-hidden') : ''}`}
        data-testid="card-body"
      >
        {props.children}
      </div>

      {/* Dimmed indicator */}
      <Show when={props.isDimmed}>
        <div
          class="absolute top-1 left-1 px-1 py-0.5 rounded text-[9px] text-muted bg-surface-hover/80"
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
