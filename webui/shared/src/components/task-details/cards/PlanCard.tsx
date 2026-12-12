/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PlanCard -- Card for PLAN events (todo list from agent).
 *
 * This component renders agent plan/todo list with:
 * - Status icons: pending (gray), in_progress (cyan), completed (green)
 * - Priority emphasis for high-priority items
 * - Animated transitions when status changes
 * - Support for plan updates
 *
 * **M0.6 Implementation**: Specialized card for plan/todo events.
 *
 * **Design Guidelines**:
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Typography: Manrope for UI
 */

import { For, Show, type JSX } from 'solid-js';

import { format, t } from '../../../l10n';
import { ActivityCard } from '../ActivityCard.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Status of a plan entry.
 */
export type PlanEntryStatus = 'pending' | 'in_progress' | 'completed';

/**
 * Priority level of a plan entry.
 */
export type PlanEntryPriority = 'high' | 'medium' | 'low';

/**
 * Individual plan/todo entry.
 */
export interface PlanEntry {
  /** The content/description of the plan item */
  content: string;
  /** Current status of the item */
  status: PlanEntryStatus;
  /** Optional priority level */
  priority?: PlanEntryPriority;
}

/**
 * Props for the PlanCard component.
 */
export interface PlanCardProps {
  /** List of plan entries */
  entries: PlanEntry[];
  /** Whether this is an update to an existing plan */
  isUpdate?: boolean;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Gets the status icon for a plan entry.
 *
 * @param status - The entry status
 * @returns Icon string representation
 */
function getStatusIcon(status: PlanEntryStatus): string {
  const icons: Record<PlanEntryStatus, string> = {
    pending: '○',
    in_progress: '●',
    completed: '✓',
  };
  return icons[status];
}

/**
 * Gets the color classes for a status.
 *
 * @param status - The entry status
 * @returns Tailwind color classes
 */
function getStatusColor(status: PlanEntryStatus): string {
  const colors: Record<PlanEntryStatus, string> = {
    pending: 'text-muted',
    in_progress: 'text-brand-primary',
    completed: 'text-status-success',
  };
  return colors[status];
}

/**
 * Gets the text color for a status.
 *
 * @param status - The entry status
 * @returns Tailwind text color class
 */
function getTextColor(status: PlanEntryStatus): string {
  const colors: Record<PlanEntryStatus, string> = {
    pending: 'text-secondary',
    in_progress: 'text-heading font-medium',
    completed: 'text-muted line-through',
  };
  return colors[status];
}

/**
 * Gets the background styling for a priority.
 *
 * @param priority - The priority level
 * @param status - The entry status
 * @returns Tailwind background classes
 */
function getPriorityBackground(
  priority: PlanEntryPriority | undefined,
  status: PlanEntryStatus,
): string {
  // Only apply priority styling if not completed
  if (status === 'completed') {
    return '';
  }

  const backgrounds: Record<PlanEntryPriority, string> = {
    high: 'bg-status-waiting/10 border-status-waiting/30',
    medium: '',
    low: 'opacity-75',
  };

  return priority ? backgrounds[priority] : '';
}

/**
 * Gets the priority indicator.
 *
 * @param priority - The priority level
 * @returns Priority indicator element or null
 */
function getPriorityIndicator(priority: PlanEntryPriority | undefined): string | null {
  if (priority === 'high') {
    return '!';
  }
  return null;
}

/**
 * Calculates progress statistics from entries.
 *
 * @param entries - Array of plan entries
 * @returns Object with completed count and total count
 */
function getProgress(entries: PlanEntry[]): { completed: number; total: number } {
  const completed = entries.filter(e => e.status === 'completed').length;
  return { completed, total: entries.length };
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Individual plan entry component.
 */
function PlanEntryItem(props: { entry: PlanEntry; index: number }): JSX.Element {
  const statusIcon = () => getStatusIcon(props.entry.status);
  const statusColor = () => getStatusColor(props.entry.status);
  const textColor = () => getTextColor(props.entry.status);
  const priorityBg = () => getPriorityBackground(props.entry.priority, props.entry.status);
  const priorityIndicator = () => getPriorityIndicator(props.entry.priority);

  return (
    <div
      class={`
        flex items-start gap-2
        px-3 py-2 rounded-md
        border border-bdr
        ${priorityBg()}
        transition-all duration-slow
        ${props.entry.status === 'in_progress' ? 'bg-brand-primary/5 border-brand-primary/30' : 'bg-surface-page/30'}
      `}
      data-testid={`plan-entry-${props.index}`}
      data-status={props.entry.status}
      data-priority={props.entry.priority}
    >
      {/* Status icon */}
      <span
        class={`
          flex-shrink-0 mt-0.5
          text-lg leading-none
          ${statusColor()}
          ${props.entry.status === 'in_progress' ? 'animate-pulse font-bold' : ''}
        `}
        aria-hidden="true"
        data-testid={`plan-entry-icon-${props.index}`}
      >
        {statusIcon()}
      </span>

      {/* Content */}
      <div class="flex-1 min-w-0">
        <span
          class={`text-sm ${textColor()}`}
          dir="auto"
          data-testid={`plan-entry-content-${props.index}`}
        >
          {props.entry.content}
        </span>

        {/* Priority indicator for high priority */}
        <Show when={priorityIndicator() && props.entry.status !== 'completed'}>
          <span
            class="ms-2 text-status-waiting-text font-bold"
            title={format(t`High priority`)}
            data-testid={`plan-entry-priority-${props.index}`}
          >
            {priorityIndicator()}
          </span>
        </Show>
      </div>

      {/* Status label for in_progress */}
      <Show when={props.entry.status === 'in_progress'}>
        <span
          class={`
            flex-shrink-0
            px-1.5 py-0.5 rounded
            text-xs font-medium
            bg-brand-primary/20 text-brand border border-brand-primary/30
          `}
          data-testid={`plan-entry-active-badge-${props.index}`}
        >
          {format(t({ ctx: 'plan item state' })`Active`)}
        </span>
      </Show>
    </div>
  );
}

/**
 * Progress bar component showing completion status.
 */
function ProgressBar(props: { completed: number; total: number }): JSX.Element {
  const percentage = () =>
    props.total > 0 ? Math.round((props.completed / props.total) * 100) : 0;
  const progressText = () => {
    const completed = props.completed;
    const total = props.total;
    const percent = percentage();
    return format(
      t({
        comment:
          'completed: plan items done; total: all plan items; percent: completed share, 0-100',
      })`${completed}/${total} (${percent}%)`,
    );
  };

  return (
    <div class="mb-3" data-testid="plan-progress">
      <div class="flex items-center justify-between mb-1">
        <span class="text-xs text-muted">{format(t`Progress`)}</span>
        <span class="text-xs text-secondary">{progressText()}</span>
      </div>
      <div class="h-1.5 bg-surface-hover rounded-full overflow-hidden">
        <div
          class={`
            h-full rounded-full
            transition-all duration-slow ease-out
            ${percentage() === 100 ? 'bg-status-success' : 'bg-brand-primary'}
          `}
          style={{ width: `${percentage()}%` }}
          role="progressbar"
          aria-valuenow={props.completed}
          aria-valuemin={0}
          aria-valuemax={props.total}
          data-testid="progress-bar-fill"
        />
      </div>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * PlanCard component for rendering agent plan/todo events.
 *
 * Features:
 * - Status icons: pending (gray), in_progress (cyan), completed (green)
 * - Priority emphasis for high-priority items
 * - Animated transitions when status changes
 * - Progress bar showing completion status
 * - Support for plan updates
 */
export function PlanCard(props: PlanCardProps): JSX.Element {
  // Generate title
  const title = () => {
    if (props.isUpdate) {
      return format(t`Plan Updated`);
    }
    return format(t`Agent Plan`);
  };

  // Calculate progress
  const progress = () => getProgress(props.entries);

  // Handle copy - copy all plan entries
  const handleCopy = () => {
    const lines = props.entries.map(entry => {
      const statusMarker = entry.status === 'completed' ? '[x]' : '[ ]';
      const priority = entry.priority === 'high' ? ' (!)' : '';
      return `${statusMarker} ${entry.content}${priority}`;
    });
    void navigator.clipboard.writeText(lines.join('\n'));
  };

  return (
    <ActivityCard
      type="plan"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div data-testid="plan-card-content">
        {/* Update badge */}
        <Show when={props.isUpdate}>
          <div
            class={`
              mb-3 inline-flex items-center gap-1.5
              px-2 py-1 rounded-md
              bg-status-waiting/10 border border-status-waiting/30
              text-xs text-status-waiting-text
            `}
            data-testid="plan-update-badge"
          >
            <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15"
              />
            </svg>
            <span>{format(t`Plan updated`)}</span>
          </div>
        </Show>

        {/* Progress bar */}
        <Show when={props.entries.length > 0}>
          <ProgressBar completed={progress().completed} total={progress().total} />
        </Show>

        {/* Plan entries */}
        <div class="space-y-2" data-testid="plan-entry-list">
          <For each={props.entries}>
            {(entry, index) => <PlanEntryItem entry={entry} index={index()} />}
          </For>
        </div>

        {/* Empty state */}
        <Show when={props.entries.length === 0}>
          <p class="text-sm text-muted italic py-2" data-testid="plan-empty-state">
            {format(t`No plan items`)}
          </p>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default PlanCard;
