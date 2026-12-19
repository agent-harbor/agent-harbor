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
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Cards: bg-surface-overlay, border border-bdr, rounded-lg
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, type JSX, type ParentComponent } from 'solid-js';

import { format, t } from '../../l10n';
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
  | 'anti-halting'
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
  /** Index in the timeline (a speaker's rows alternate a tint) */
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
  /**
   * A row of the feed rather than a box: no frame, its text on the feed's
   * text edge (the Started event, activity-feed.md FEED-37).
   */
  frameless?: boolean;
}

// =============================================================================
// Shared Style Constants
// =============================================================================

/** Tailwind class for subtle file-list separators (used by ReadCard and EditedCard). */
export const FILE_LIST_SEPARATOR = 'border-b border-bdr last:border-b-0';

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * The kind's line icon: lucide's 24 px outlines (ISC), drawn in the label's
 * colour, so the card headers read like the feed rows' line icons (no emoji).
 */
const CARD_ICON_PATHS: Record<ActivityCardTypeLabel, string> = {
  thought:
    'M9.94 15.5a2 2 0 0 0-1.44-1.44l-6.13-1.58a.5.5 0 0 1 0-.96L8.5 9.94A2 2 0 0 0 9.94 8.5l1.58-6.14a.5.5 0 0 1 .96 0l1.58 6.14a2 2 0 0 0 1.44 1.44l6.14 1.58a.5.5 0 0 1 0 .96l-6.14 1.58a2 2 0 0 0-1.44 1.44l-1.58 6.14a.5.5 0 0 1-.96 0z',
  ran: 'm4 17 6-6-6-6M12 19h8',
  edited:
    'M21.17 6.81a1 1 0 0 0-3.98-3.99L3.84 16.17a2 2 0 0 0-.5.83l-1.32 4.35a.5.5 0 0 0 .62.62l4.35-1.32a2 2 0 0 0 .83-.5z',
  read: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7ZM14 2v4a2 2 0 0 0 2 2h4M10 9H8M16 13H8M16 17H8',
  deleted: 'M3 6h18M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2',
  plan: 'm3 17 2 2 4-4M3 7l2 2 4-4M13 6h8M13 12h8M13 18h8',
  user: 'M12 3a5 5 0 1 0 0 10 5 5 0 0 0 0-10ZM20 21a8 8 0 0 0-16 0',
  completed: 'M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20Zm-3 10 2 2 4-4',
  feedback: 'M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z',
  'agent-question': 'M7.9 20A9 9 0 1 0 4 16.1L2 22ZM9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3M12 17h.01',
  'anti-halting': 'M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z',
  'sub-agent':
    'M12 8V4H8M6 8h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2ZM2 14h2M20 14h2M15 13v2M9 13v2',
  delegation:
    'M17 16h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1h-4a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1ZM3 16h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1ZM10 2h4a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1h-4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1ZM5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3M12 12V8',
  orchestration:
    'M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20ZM12 6a6 6 0 1 0 0 12 6 6 0 0 0 0-12ZM12 10a2 2 0 1 0 0 4 2 2 0 0 0 0-4Z',
  'llm-request':
    'M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z',
  started: 'M4 15s1-1 4-1 5 2 8 2 4-1 4-1V3s-1 1-4 1-5-2-8-2-4 1-4 1zM4 22v-7',
};

/**
 * The kind's name in the header, in sentence case (one grammar with the feed's
 * rows), in the current locale.
 */
function cardKindLabel(type: ActivityCardTypeLabel): string {
  switch (type) {
    case 'thought':
      return format(t({ ctx: 'activity card kind' })`Thought`);
    case 'ran':
      return format(t({ ctx: 'activity card kind' })`Command`);
    case 'edited':
      return format(t({ ctx: 'activity card kind' })`Edit`);
    case 'read':
      return format(t({ ctx: 'activity card kind' })`Read`);
    case 'deleted':
      return format(t({ ctx: 'activity card kind' })`Deleted`);
    case 'plan':
      return format(t({ ctx: 'activity card kind' })`Plan`);
    case 'user':
      return format(t({ ctx: 'activity card kind' })`Message`);
    case 'completed':
      return format(t({ ctx: 'activity card kind' })`Completed`);
    case 'feedback':
      return format(t({ ctx: 'activity card kind' })`Feedback`);
    case 'agent-question':
      return format(t({ ctx: 'activity card kind' })`Question`);
    case 'anti-halting':
      return format(t({ ctx: 'activity card kind' })`Anti-Halt`);
    case 'sub-agent':
      return format(t({ ctx: 'activity card kind' })`Sub-agent`);
    case 'delegation':
      return format(t({ ctx: 'activity card kind' })`Delegation`);
    case 'orchestration':
      return format(t({ ctx: 'activity card kind' })`Harbor`);
    case 'llm-request':
      return format(t({ ctx: 'activity card kind' })`LLM request`);
    case 'started':
      return format(t({ ctx: 'activity card kind' })`Started`);
  }
}

/** The kind's line icon (14 px, `currentColor`). */
export function CardKindIcon(props: { type: ActivityCardTypeLabel; class?: string }): JSX.Element {
  return (
    <svg
      class={props.class ?? 'size-3.5 flex-none'}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      data-card-icon={props.type}
    >
      <path d={CARD_ICON_PATHS[props.type]} />
    </svg>
  );
}

/**
 * Gets the accent color class for a card type (the kind label and its icon).
 * A status kind takes its status token; a question the question accent.
 */
function getCardAccentColor(type: ActivityCardTypeLabel): string {
  const colors: Record<ActivityCardTypeLabel, string> = {
    thought: 'text-[var(--lane-7)]',
    ran: 'text-[var(--lane-1)]',
    edited: 'text-[var(--lane-4)]',
    read: 'text-[var(--lane-5)]',
    deleted: 'text-status-error-text',
    plan: 'text-[var(--lane-3)]',
    user: 'text-[var(--lane-8)]',
    completed: 'text-status-success-text',
    feedback: 'text-[var(--lane-9)]',
    // The agent is STOPPED on this question: the question accent, apart
    // from an async feedback card (teal).
    'agent-question': 'text-question-fg',
    'anti-halting': 'text-status-warning-text',
    'sub-agent': 'text-[var(--lane-10)]',
    delegation: 'text-[var(--lane-9)]',
    orchestration: 'text-[var(--lane-3)]',
    'llm-request': 'text-[var(--lane-11)]',
    started: 'text-brand',
  };
  return colors[type] ?? 'text-secondary';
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
  // The card's accessible name. `kind` stays the machine kind key, as before.
  const cardName = () => {
    const kind = props.type;
    const title = String(props.title);
    return format(
      t({
        comment: 'kind: the card kind key (ran, edited, user, ...); title: the card title',
      })`${kind} activity card: ${title}`,
    );
  };
  // A kind card (no sender) is one framed box, its edge >= 3:1 (WUI-HF-5);
  // a speaker's row (a turn, Harbor's note) is a feed row: no frame, the
  // alternating tint for rhythm.
  const frameClass = () =>
    props.senderName
      ? (props.index ?? 0) % 2 === 0
        ? 'bg-surface-hover/20'
        : ''
      : props.frameless
        ? ''
        : 'rounded-lg border border-bdr-interactive';

  return (
    <article
      class={`
        relative group/card
        ${frameClass()}
        transition-colors duration-fast
        ${props.isDimmed ? 'opacity-50 grayscale-[30%]' : ''}
      `}
      data-testid="activity-card"
      data-card-type={props.type}
      aria-label={cardName()}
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
                props.type === 'user' ? 'var(--lane-8)' : 'var(--brand-primary)',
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
                  class={`inline-flex flex-shrink-0 items-center gap-1.5 whitespace-nowrap text-xs font-semibold ${accentColor()}`}
                  data-testid="card-kind"
                >
                  <CardKindIcon type={props.type} />
                  {cardKindLabel(props.type)}
                </span>
                <Show when={props.title && !props.titleInBody}>
                  <span class="text-muted text-xs" aria-hidden="true">
                    ·
                  </span>
                  <h4
                    class="min-w-0 text-xs text-secondary truncate"
                    title={props.title}
                    dir="auto"
                    data-testid="card-title"
                  >
                    {props.title}
                  </h4>
                </Show>
                <DimmedChip when={props.isDimmed} />
              </>
            }
          >
            <span
              class="min-w-0 text-xs font-semibold text-primary break-words"
              data-testid="card-sender"
              dir="auto"
              title={props.senderTitle}
            >
              {props.senderName}
            </span>
            <Show when={props.actionLabel && !props.titleInBody}>
              <span class="text-muted text-xs" aria-hidden="true">
                ·
              </span>
              <span class="min-w-0 text-xs text-muted break-words" title={props.actionTitle}>
                {props.actionLabel}
              </span>
            </Show>
            <Show when={props.meta}>
              <span class="min-w-0 text-[11px] text-muted">{props.meta}</span>
            </Show>
            <DimmedChip when={props.isDimmed} />
          </Show>
        </div>

        {/* Controls — visible on hover */}
        <div
          class="flex flex-shrink-0 items-center gap-1.5 opacity-70 transition-opacity duration-fast sm:opacity-0 sm:group-hover/card:opacity-100"
          data-testid="card-control-box"
        >
          <Show when={props.onCopy}>
            <button
              onClick={e => {
                e.stopPropagation();
                handleCopy();
              }}
              class="p-0.5 rounded text-muted hover:text-primary transition-colors"
              title={isCopied() ? format(t`Copied!`) : format(t({ ctx: 'verb' })`Copy`)}
              aria-label={
                isCopied() ? format(t`Activity content copied`) : format(t`Copy activity content`)
              }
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
              title={
                isExpanded()
                  ? format(t({ ctx: 'verb' })`Collapse`)
                  : format(t({ ctx: 'verb' })`Expand`)
              }
              aria-label={
                isExpanded()
                  ? format(t`Collapse activity content`)
                  : format(t`Expand activity content`)
              }
              aria-expanded={isExpanded()}
              data-testid="card-expand-button"
            >
              <svg
                class={`w-3.5 h-3.5 transition-transform duration-base ${isExpanded() ? 'rotate-180' : ''}`}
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
          <time class="text-[11px] text-muted font-mono" data-testid="card-timestamp">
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
    </article>
  );
};

/** The fork-point mark: a chip in the header row, after the title (never over it). */
function DimmedChip(props: { when: boolean | undefined }): JSX.Element {
  return (
    <Show when={props.when}>
      <span
        class="flex-shrink-0 rounded border border-bdr-interactive px-1.5 text-[11px] leading-4 text-secondary"
        data-testid="dimmed-indicator"
      >
        {format(t({ ctx: 'fork state' })`Forked`)}
      </span>
    </Show>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ActivityCard;
