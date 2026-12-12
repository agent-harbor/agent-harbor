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
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Dark surface backgrounds
 * - Status colors: gray (planned), blue (in_progress), green (completed), red (blocked)
 */

import { For, Show, type JSX } from 'solid-js';

import { currentLocalizer, format, t, useProvidedLocalizer } from '../../l10n';
import {
  getMilestoneStatusIcon,
  getMilestoneStatusColor,
  getDeliverableProgress,
  planProgress,
  progressPercent,
  progressText,
  getBlockedReason,
  sortByDependency,
  type Milestone,
  type MilestoneStatus,
  type PlanProgress,
} from '../../viewmodel/milestone-vm.js';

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
  /**
   * The plan's progress when `milestones` cannot tell it (a plan known by its
   * counts: a campaign's record, a branch's campaigns); default: from
   * `milestones` (their statuses and deliverables).
   */
  progress?: PlanProgress | undefined;
  /**
   * Per milestone id, a change marker (the Specs tab's milestones renderer:
   * what the session changed): a chip in its tone and an optional detail line.
   */
  annotations?: Readonly<Record<string, MilestoneAnnotation>>;
  /** Show each milestone's id before its title (a plan file's view, where ids are cited). */
  showIds?: boolean;
  /** The status as written, per id, when it is not one of the four (`partially_completed`). */
  statusText?: Readonly<Record<string, string>>;
}

export interface MilestoneAnnotation {
  chip: string;
  tone: 'success' | 'brand' | 'error';
  detail?: string;
}

const ANNOTATION_CHIP: Record<MilestoneAnnotation['tone'], string> = {
  success: 'chip-success',
  brand: 'chip-brand',
  error: 'chip-error',
};

/**
 * A milestone status as its badge shows it, in lower case. A status this list
 * does not know is shown as written, its underscores as spaces.
 */
function statusLabel(status: string): string {
  switch (status) {
    case 'planned':
      return format(t({ ctx: 'milestone status, lower case' })`planned`);
    case 'in_progress':
      return format(t({ ctx: 'milestone status, lower case' })`in progress`);
    case 'completed':
      return format(t({ ctx: 'milestone status, lower case' })`completed`);
    case 'blocked':
      return format(t({ ctx: 'milestone status, lower case' })`blocked`);
    default:
      return status.replace(/_/g, ' ');
  }
}

/** A completion date, in the current locale's medium date style (`Dec 12, 2026`). */
function completedLabel(completedAt: string): string {
  const locale = (useProvidedLocalizer() ?? currentLocalizer()).locale;
  const date = new Date(completedAt).toLocaleDateString(locale, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
  });
  return format(t({ comment: 'date: the date the milestone was completed' })`Completed: ${date}`);
}

/** What a milestone's own plan is on now, after its counts (`· now M3`). */
function nowLabel(current: string): string {
  return format(
    t({
      comment: 'current: the id or name of the milestone being worked on now',
    })`· now ${current}`,
  );
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

// The status tokens (they follow the theme; the 400 hues stayed pale and the
// tinted cards loud in light).
function statusColorClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'text-status-success-text';
    case 'info':
      return 'text-status-active-text';
    case 'error':
      return 'text-status-error-text';
    case 'muted':
      return 'text-muted';
    default:
      return 'text-secondary';
  }
}

/** The status badge: the shared chip in the state's tone. */
function statusChipClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'chip-success';
    case 'info':
      return 'chip-active';
    case 'error':
      return 'chip-error';
    case 'muted':
      return 'chip-skipped';
    default:
      return 'chip-neutral';
  }
}

function statusLineClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-status-success/50';
    case 'info':
      return 'bg-status-active/50';
    case 'error':
      return 'bg-status-error/40';
    default:
      return 'bg-bdr-subtle';
  }
}

function statusDotClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-status-success border-status-success/30';
    case 'info':
      return 'bg-status-active border-status-active/30';
    case 'error':
      return 'bg-status-error border-status-error/30';
    default:
      return 'bg-surface-hover border-bdr-interactive';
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

/**
 * The overall progress: the percentage done (deliverables, else milestones)
 * on the bar, and both ratios under it (the operator, 2026-11-24: "print both
 * milestones and deliverable rations in tooltips and detailed progress popups").
 */
function ProgressBar(props: { progress: PlanProgress }): JSX.Element {
  const percent = () => progressPercent(props.progress);
  return (
    <div class="mb-4" data-testid="progress-bar">
      <div class="flex items-center justify-between mb-1.5">
        <span class="text-xs font-medium text-secondary">{format(t`Overall Progress`)}</span>
        <span class="text-xs tabular-nums text-brand" data-testid="progress-percent">
          {percent()}%
        </span>
      </div>
      <div class="w-full h-2 bg-surface-hover rounded-full overflow-hidden border border-bdr/50">
        <div
          class="h-full rounded-full bg-brand-primary transition-all duration-slow"
          style={{ width: `${percent()}%` }}
        />
      </div>
      <div class="mt-1 text-[11px] tabular-nums text-muted" data-testid="progress-ratios">
        {progressText(props.progress)}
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
  const progress = () => props.progress ?? planProgress(props.milestones);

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
                        ? 'ring-2 ring-brand/40 ring-offset-1 ring-offset-transparent'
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
                  class={`flex-1 min-w-0 -mt-1 rounded-lg border bg-surface-card p-3 transition-colors ${
                    isCurrent() ? 'border-brand/50' : 'border-bdr-subtle'
                  }`}
                >
                  {/* Title row */}
                  <div class="flex flex-wrap items-center gap-x-2 gap-y-1 mb-1">
                    <StatusIcon status={milestone.status} />
                    <Show when={props.showIds}>
                      <span class="font-mono text-xs text-muted" dir="ltr">
                        {milestone.id}
                      </span>
                    </Show>
                    <span class="min-w-0 text-sm font-medium text-primary" dir="auto">
                      {milestone.title}
                    </span>
                    {/* The status badge and the current indicator, kept together
                        when a long title wraps them onto a second line. */}
                    <span class="inline-flex shrink-0 items-center gap-2">
                      <span class={`chip ${statusChipClass(color())}`}>
                        {props.statusText?.[milestone.id]?.replace(/_/g, ' ') ??
                          statusLabel(milestone.status)}
                      </span>
                      <Show when={isCurrent()}>
                        <span class="chip chip-brand">
                          {format(t({ ctx: 'the milestone in progress' })`Current`)}
                        </span>
                      </Show>
                    </span>
                    <Show when={props.annotations?.[milestone.id]}>
                      {a => (
                        <span
                          class={`chip ${ANNOTATION_CHIP[a().tone]} ms-auto`}
                          data-testid={`milestone-change-${milestone.id}`}
                        >
                          {a().chip}
                        </span>
                      )}
                    </Show>
                  </div>
                  <Show when={props.annotations?.[milestone.id]?.detail}>
                    {detail => <div class="mt-0.5 text-[11px] text-brand">{detail()}</div>}
                  </Show>

                  {/* Blocked reason */}
                  <Show when={blockedReason()}>
                    <div
                      class="text-xs text-status-error-text mt-1 flex items-center gap-1"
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

                  {/* A plan of its own (a branch's campaign): its counts, in the
                      summary's words. */}
                  <Show when={milestone.progress}>
                    {p => (
                      <div
                        class="mt-1 text-[11px] tabular-nums text-muted"
                        data-testid="milestone-progress"
                      >
                        {progressText(p())}
                        {milestone.current ? ` ${nowLabel(milestone.current)}` : ''}
                      </div>
                    )}
                  </Show>

                  {/* Deliverables */}
                  <Show when={milestone.deliverables.length > 0}>
                    <div class="mt-2">
                      <div class="text-[11px] tabular-nums text-muted mb-1">
                        {deliverableText()}
                      </div>
                      <div class="space-y-0.5">
                        <For each={milestone.deliverables}>
                          {deliverable => (
                            <div
                              class="flex items-center gap-1.5 text-xs"
                              data-testid="deliverable"
                            >
                              <span
                                class={`flex-shrink-0 ${deliverable.done ? 'text-status-success-text' : 'text-muted'}`}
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
                                class={`${deliverable.done ? 'text-secondary line-through' : 'text-primary'}`}
                                dir="auto"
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
                    <div class="text-[11px] text-muted mt-2">
                      {completedLabel(milestone.completedAt!)}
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
        <div class="text-center py-8 text-muted text-sm">
          {format(t`No milestones defined yet.`)}
        </div>
      </Show>

      {/* Loading state */}
      <Show when={props.loading}>
        <div class="text-center py-8 text-muted text-sm animate-pulse">
          {format(t`Loading milestones...`)}
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default MilestoneTracker;
