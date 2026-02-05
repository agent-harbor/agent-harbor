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
 * - Brand Cyan: #00fff7 (primary accent, in_progress)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - Success: #10b981 (green-500, completed)
 * - Muted: #6b7280 (gray-500, pending)
 * - Typography: Manrope for UI
 */

import { For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard';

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
    pending: 'text-gray-500',
    in_progress: 'text-cyan-400',
    completed: 'text-green-400',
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
    pending: 'text-gray-400',
    in_progress: 'text-white font-medium',
    completed: 'text-gray-500 line-through',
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
  status: PlanEntryStatus
): string {
  // Only apply priority styling if not completed
  if (status === 'completed') {
    return '';
  }

  const backgrounds: Record<PlanEntryPriority, string> = {
    high: 'bg-yellow-950/30 border-yellow-700/30',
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
  const completed = entries.filter((e) => e.status === 'completed').length;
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
        border border-gray-800
        ${priorityBg()}
        transition-all duration-300
        ${props.entry.status === 'in_progress' ? 'bg-cyan-950/20 border-cyan-700/30' : 'bg-gray-950/30'}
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
          data-testid={`plan-entry-content-${props.index}`}
        >
          {props.entry.content}
        </span>

        {/* Priority indicator for high priority */}
        <Show when={priorityIndicator() && props.entry.status !== 'completed'}>
          <span
            class="ml-2 text-yellow-400 font-bold"
            title="High priority"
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
            bg-cyan-500/20 text-cyan-400 border border-cyan-500/30
          `}
          data-testid={`plan-entry-active-badge-${props.index}`}
        >
          Active
        </span>
      </Show>
    </div>
  );
}

/**
 * Progress bar component showing completion status.
 */
function ProgressBar(props: { completed: number; total: number }): JSX.Element {
  const percentage = () => props.total > 0 ? Math.round((props.completed / props.total) * 100) : 0;

  return (
    <div class="mb-3" data-testid="plan-progress">
      <div class="flex items-center justify-between mb-1">
        <span class="text-xs text-gray-500">Progress</span>
        <span class="text-xs text-gray-400">
          {props.completed}/{props.total} ({percentage()}%)
        </span>
      </div>
      <div class="h-1.5 bg-gray-800 rounded-full overflow-hidden">
        <div
          class={`
            h-full rounded-full
            transition-all duration-500 ease-out
            ${percentage() === 100 ? 'bg-green-500' : 'bg-cyan-500'}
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
      return 'Plan Updated';
    }
    return 'Agent Plan';
  };

  // Calculate progress
  const progress = () => getProgress(props.entries);

  // Handle copy - copy all plan entries
  const handleCopy = () => {
    const lines = props.entries.map((entry) => {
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
              bg-yellow-950/30 border border-yellow-700/30
              text-xs text-yellow-400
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
            <span>Plan updated</span>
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
          <p
            class="text-sm text-gray-500 italic py-2"
            data-testid="plan-empty-state"
          >
            No plan items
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
