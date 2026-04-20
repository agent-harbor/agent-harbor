/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 14: Milestone Tracker Component
 *
 * Vertical timeline of milestones with status icons, connecting lines,
 * deliverable checklists, and a progress bar. Highlights the current
 * milestone and shows dependency information for blocked milestones.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (milestone-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Dark surface backgrounds
 * - Status colors: gray (planned), blue (in_progress), green (completed), red (blocked)
 */

import { For, Show, type JSX } from 'solid-js';
import {
  getMilestoneStatusIcon,
  getMilestoneStatusColor,
  calculateProgress,
  getDeliverableProgress,
  getBlockedReason,
  sortByDependency,
  type Milestone,
  type MilestoneStatus,
} from '~/viewmodel/milestone-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the MilestoneTracker component.
 */
export interface MilestoneTrackerProps {
  /** Array of milestones to display */
  milestones: Milestone[];
  /** ID of the currently active milestone */
  currentMilestone?: string;
  /** Whether data is loading */
  loading?: boolean;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function statusColorClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'text-emerald-400';
    case 'info':
      return 'text-blue-400';
    case 'error':
      return 'text-red-400';
    case 'muted':
      return 'text-gray-500';
    default:
      return 'text-secondary';
  }
}

function statusBgClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-emerald-400/10 border-emerald-400/20';
    case 'info':
      return 'bg-blue-400/10 border-blue-400/20';
    case 'error':
      return 'bg-red-400/10 border-red-400/20';
    case 'muted':
      return 'bg-gray-500/10 border-gray-500/20';
    default:
      return 'bg-surface-hover border-default';
  }
}

function statusLineClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-emerald-400/50';
    case 'info':
      return 'bg-blue-400/50';
    case 'error':
      return 'bg-red-400/30';
    case 'muted':
      return 'bg-gray-600';
    default:
      return 'bg-gray-600';
  }
}

function statusDotClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-emerald-400 border-emerald-400/30';
    case 'info':
      return 'bg-blue-400 border-blue-400/30';
    case 'error':
      return 'bg-red-400 border-red-400/30';
    case 'muted':
      return 'bg-gray-600 border-gray-500/30';
    default:
      return 'bg-gray-600 border-gray-500/30';
  }
}

// =============================================================================
// Sub-components
// =============================================================================

function StatusIcon(props: { status: MilestoneStatus }): JSX.Element {
  const iconName = () => getMilestoneStatusIcon(props.status);
  const color = () => statusColorClass(getMilestoneStatusColor(props.status));

  return (
    <span class={`${color()} flex-shrink-0`} data-icon={iconName()}>
      <Show when={iconName() === 'check-circle'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
      <Show when={iconName() === 'clock'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M12 8v4l3 3m6-3a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
      <Show when={iconName() === 'x-circle'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M10 14l2-2m0 0l2-2m-2 2l-2-2m2 2l2 2m7-2a9 9 0 11-18 0 9 9 0 0118 0z"
          />
        </svg>
      </Show>
      <Show when={iconName() === 'circle'}>
        <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <circle cx="12" cy="12" r="9" stroke-width="2" />
        </svg>
      </Show>
    </span>
  );
}

function ProgressBar(props: { progress: number }): JSX.Element {
  return (
    <div class="mb-4" data-testid="progress-bar">
      <div class="flex items-center justify-between mb-1.5">
        <span class="text-xs font-medium text-secondary">Overall Progress</span>
        <span class="text-xs font-mono text-cyan-400">{props.progress}%</span>
      </div>
      <div class="w-full h-2 bg-surface-hover rounded-full overflow-hidden border border-default/50">
        <div
          class="h-full bg-gradient-to-r from-cyan-500 to-cyan-400 rounded-full transition-all duration-500"
          style={{ width: `${props.progress}%` }}
        />
      </div>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Milestone Tracker.
 *
 * Vertical timeline displaying:
 * - Progress bar at top showing overall completion
 * - Each milestone: status icon, title, status badge, deliverable checklist
 * - Connecting lines between milestones
 * - Current milestone highlighted
 * - Blocked reason for blocked milestones
 * - Completion date for completed milestones
 */
export function MilestoneTracker(props: MilestoneTrackerProps): JSX.Element {
  const sortedMilestones = () => sortByDependency(props.milestones);
  const progress = () => calculateProgress(props.milestones);

  return (
    <div class="w-full" data-testid="milestone-tracker">
      {/* Progress bar */}
      <ProgressBar progress={progress()} />

      {/* Timeline */}
      <div class="relative" data-testid="milestone-timeline">
        <For each={sortedMilestones()}>
          {(milestone, index) => {
            const isLast = () => index() === sortedMilestones().length - 1;
            const isCurrent = () => milestone.id === props.currentMilestone;
            const color = () => getMilestoneStatusColor(milestone.status);
            const blockedReason = () => getBlockedReason(milestone, props.milestones);
            const deliverableText = () => getDeliverableProgress(milestone);

            return (
              <div
                class={`relative flex gap-4 ${isLast() ? '' : 'pb-6'}`}
                data-testid={`milestone-${milestone.id}`}
              >
                {/* Timeline dot and line */}
                <div class="flex flex-col items-center flex-shrink-0">
                  {/* Dot */}
                  <div
                    class={`w-4 h-4 rounded-full border-2 flex-shrink-0 z-10 ${statusDotClass(color())} ${
                      isCurrent()
                        ? 'ring-2 ring-cyan-400/30 ring-offset-1 ring-offset-transparent'
                        : ''
                    }`}
                  />
                  {/* Connecting line */}
                  <Show when={!isLast()}>
                    <div class={`w-0.5 flex-1 mt-1 ${statusLineClass(color())}`} />
                  </Show>
                </div>

                {/* Milestone content */}
                <div
                  class={`flex-1 min-w-0 -mt-1 rounded-lg p-3 border transition-colors ${
                    isCurrent() ? 'bg-cyan-400/5 border-cyan-400/20' : `${statusBgClass(color())}`
                  }`}
                >
                  {/* Title row */}
                  <div class="flex items-center gap-2 mb-1">
                    <StatusIcon status={milestone.status} />
                    <span class="text-sm font-medium text-primary truncate">{milestone.title}</span>
                    {/* Status badge */}
                    <span
                      class={`text-[10px] px-1.5 py-0.5 rounded-full capitalize flex-shrink-0 ${statusColorClass(color())} ${statusBgClass(color())}`}
                    >
                      {milestone.status.replace('_', ' ')}
                    </span>
                    {/* Current indicator */}
                    <Show when={isCurrent()}>
                      <span class="text-[10px] px-1.5 py-0.5 rounded-full bg-cyan-400/10 text-cyan-400 border border-cyan-400/20 flex-shrink-0">
                        Current
                      </span>
                    </Show>
                  </div>

                  {/* Blocked reason */}
                  <Show when={blockedReason()}>
                    <div
                      class="text-xs text-red-400/80 mt-1 flex items-center gap-1"
                      data-testid="blocked-reason"
                    >
                      <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
                        />
                      </svg>
                      {blockedReason()}
                    </div>
                  </Show>

                  {/* Deliverables */}
                  <Show when={milestone.deliverables.length > 0}>
                    <div class="mt-2">
                      <div class="text-[10px] text-muted mb-1">
                        Deliverables ({deliverableText()})
                      </div>
                      <div class="space-y-0.5">
                        <For each={milestone.deliverables}>
                          {deliverable => (
                            <div
                              class="flex items-center gap-1.5 text-xs"
                              data-testid="deliverable"
                            >
                              <span
                                class={`flex-shrink-0 ${deliverable.done ? 'text-emerald-400' : 'text-gray-600'}`}
                              >
                                <Show
                                  when={deliverable.done}
                                  fallback={
                                    <svg
                                      class="w-3.5 h-3.5"
                                      fill="none"
                                      stroke="currentColor"
                                      viewBox="0 0 24 24"
                                    >
                                      <rect
                                        x="3"
                                        y="3"
                                        width="18"
                                        height="18"
                                        rx="2"
                                        stroke-width="2"
                                      />
                                    </svg>
                                  }
                                >
                                  <svg
                                    class="w-3.5 h-3.5"
                                    fill="none"
                                    stroke="currentColor"
                                    viewBox="0 0 24 24"
                                  >
                                    <path
                                      stroke-linecap="round"
                                      stroke-linejoin="round"
                                      stroke-width="2"
                                      d="M9 12l2 2 4-4"
                                    />
                                    <rect
                                      x="3"
                                      y="3"
                                      width="18"
                                      height="18"
                                      rx="2"
                                      stroke-width="2"
                                    />
                                  </svg>
                                </Show>
                              </span>
                              <span
                                class={`${deliverable.done ? 'text-muted line-through' : 'text-primary'}`}
                              >
                                {deliverable.text}
                              </span>
                            </div>
                          )}
                        </For>
                      </div>
                    </div>
                  </Show>

                  {/* Completion date */}
                  <Show when={milestone.completedAt}>
                    <div class="text-[10px] text-muted mt-2">
                      Completed:{' '}
                      {new Date(milestone.completedAt!).toLocaleDateString('en-US', {
                        year: 'numeric',
                        month: 'short',
                        day: 'numeric',
                      })}
                    </div>
                  </Show>
                </div>
              </div>
            );
          }}
        </For>
      </div>

      {/* Empty state */}
      <Show when={props.milestones.length === 0 && !props.loading}>
        <div class="text-center py-8 text-muted text-sm">No milestones defined yet.</div>
      </Show>

      {/* Loading state */}
      <Show when={props.loading}>
        <div class="text-center py-8 text-muted text-sm animate-pulse">Loading milestones...</div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default MilestoneTracker;
