/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 14: Milestone Tracking ViewModel
 *
 * Pure presentation ViewModel for milestone tracker functionality.
 * Handles status icons, colors, progress calculation, deliverable tracking,
 * blocked-reason resolution, and dependency-based sorting.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: ah-lib/specs/Milestones-Files.md
 *
 * **Usage**:
 * ```typescript
 * getMilestoneStatusIcon('completed');     // 'check-circle'
 * getMilestoneStatusColor('blocked');      // 'error'
 * calculateProgress(milestones);           // 67 (10 of 15 deliverables)
 * progressText(planProgress(milestones));  // '10 of 15 deliverables · 3 of 5 milestones'
 * getDeliverableProgress(milestone);       // '3 of 5 deliverables'
 * getBlockedReason(milestone, all);        // 'Blocked by: User Authentication'
 * sortByDependency(milestones);            // topologically sorted
 * ```
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Status of a milestone.
 */
export type MilestoneStatus = 'planned' | 'in_progress' | 'completed' | 'blocked';

/**
 * A deliverable item within a milestone.
 */
export interface MilestoneDeliverable {
  text: string;
  done: boolean;
}

/**
 * A milestone in a project's implementation plan.
 */
export interface Milestone {
  id: string;
  title: string;
  status: MilestoneStatus;
  completedAt?: string;
  deliverables: MilestoneDeliverable[];
  dependsOn?: string[];
  /**
   * The counts of a milestone that is a plan of its own whose record counts
   * its milestones and deliverables but does not list them (a branch's
   * campaign), shown in place of a checklist; `current` names its milestone
   * under way.
   */
  progress?: PlanProgress;
  current?: string;
}

// =============================================================================
// Constants
// =============================================================================

/** All valid milestone statuses */
export const ALL_MILESTONE_STATUSES: readonly MilestoneStatus[] = [
  'planned',
  'in_progress',
  'completed',
  'blocked',
] as const;

/** Status priority for display ordering (lower = shown first) */
const STATUS_PRIORITY: Record<MilestoneStatus, number> = {
  completed: 0,
  in_progress: 1,
  blocked: 2,
  planned: 3,
};

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns a semantic icon name for a milestone status.
 *
 * @param status - Milestone status
 * @returns Semantic icon name
 */
export function getMilestoneStatusIcon(status: MilestoneStatus): string {
  switch (status) {
    case 'planned':
      return 'circle';
    case 'in_progress':
      return 'clock';
    case 'completed':
      return 'check-circle';
    case 'blocked':
      return 'x-circle';
    default:
      return 'circle';
  }
}

/**
 * Returns a semantic color name for a milestone status.
 *
 * @param status - Milestone status
 * @returns Semantic color name
 */
export function getMilestoneStatusColor(status: MilestoneStatus): string {
  switch (status) {
    case 'planned':
      return 'muted';
    case 'in_progress':
      return 'info';
    case 'completed':
      return 'success';
    case 'blocked':
      return 'error';
    default:
      return 'muted';
  }
}

/** A count of things done out of a total. */
export interface ProgressRatio {
  done: number;
  total: number;
}

/**
 * A plan's progress as the pies, their tooltips and the progress popups read
 * it (WHOME-AREQ8, TOP-12): its milestones, completed of total, and its
 * deliverables, checked of total. `deliverables` is absent when they are not
 * known (a record that counts milestones only) or the plan has none.
 */
export interface PlanProgress {
  milestones: ProgressRatio;
  deliverables?: ProgressRatio;
}

/** A plan's progress from its milestones: their statuses and their deliverables' checkboxes. */
export function planProgress(milestones: readonly Milestone[]): PlanProgress {
  const deliverables = milestones.flatMap(m => m.deliverables);
  return {
    milestones: {
      done: milestones.filter(m => m.status === 'completed').length,
      total: milestones.length,
    },
    ...(deliverables.length > 0
      ? {
          deliverables: {
            done: deliverables.filter(d => d.done).length,
            total: deliverables.length,
          },
        }
      : {}),
  };
}

/**
 * The progress of several plans (a branch's campaigns, a branch's sessions):
 * their milestones summed, and their deliverables summed when every plan
 * knows its deliverables (else none, so the sum falls back to milestones
 * rather than mixing the two). `null` for no plans.
 */
export function sumPlanProgress(parts: readonly PlanProgress[]): PlanProgress | null {
  if (parts.length === 0) return null;
  const add = (a: ProgressRatio, b: ProgressRatio): ProgressRatio => ({
    done: a.done + b.done,
    total: a.total + b.total,
  });
  const milestones = parts.reduce((sum, p) => add(sum, p.milestones), { done: 0, total: 0 });
  const known = parts.every(p => p.deliverables && p.deliverables.total > 0);
  return {
    milestones,
    ...(known
      ? {
          deliverables: parts.reduce((sum, p) => add(sum, p.deliverables!), {
            done: 0,
            total: 0,
          }),
        }
      : {}),
  };
}

/**
 * The share of a plan done (0-1), what a pie's arc and a progress bar draw:
 * its deliverables checked of total (the operator, 2026-11-24: "We can count
 * the deliverables for the circles"); a plan whose deliverables are not known
 * falls back to its milestones completed of total; a plan with neither is 0
 * (an empty arc).
 */
export function progressFraction(progress: PlanProgress): number {
  const { deliverables, milestones } = progress;
  const ratio = deliverables && deliverables.total > 0 ? deliverables : milestones;
  return ratio.total > 0 ? Math.min(1, Math.max(0, ratio.done / ratio.total)) : 0;
}

/**
 * The share done as a percentage (0-100), rounded, but never 100 before
 * everything is done nor 0 once something is.
 */
export function progressPercent(progress: PlanProgress): number {
  const fraction = progressFraction(progress);
  if (fraction <= 0 || fraction >= 1) return Math.round(fraction * 100);
  return Math.min(99, Math.max(1, Math.round(fraction * 100)));
}

/**
 * Both ratios as the tooltips and the progress popups print them (the
 * operator, 2026-11-24): "9 of 19 deliverables · 0 of 3 milestones"; the
 * milestones alone when the deliverables are not known.
 */
export function progressText(progress: PlanProgress): string {
  const { deliverables, milestones } = progress;
  const ms = milestoneRatioText(milestones);
  if (!deliverables || deliverables.total <= 0) return ms;
  // The two ratios are separate messages joined by a middle dot, a list
  // separator rather than a sentence.
  return `${deliverableRatioText(deliverables)} · ${ms}`;
}

/** "3 of 5 milestones": milestones completed of total. */
export function milestoneRatioText(ratio: ProgressRatio): string {
  const total = ratio.total;
  const done = ratio.done;
  return format(
    tn(
      '{$done} of {$total} milestone',
      '{$done} of {$total} milestones',
      { total, done },
      {
        comment: 'done: milestones completed; total: milestones in the plan',
      },
    ),
  );
}

/** "3 of 5 deliverables": deliverables checked of total. */
export function deliverableRatioText(ratio: ProgressRatio): string {
  const total = ratio.total;
  const done = ratio.done;
  return format(
    tn(
      '{$done} of {$total} deliverable',
      '{$done} of {$total} deliverables',
      { total, done },
      {
        comment: 'done: deliverables checked; total: deliverables in the plan',
      },
    ),
  );
}

/**
 * Calculates overall progress as a percentage (0-100): the deliverables
 * checked of all the milestones' deliverables, or the milestones completed
 * when no milestone lists a deliverable (`progressPercent`).
 *
 * @param milestones - Array of milestones
 * @returns Progress percentage (0-100)
 */
export function calculateProgress(milestones: readonly Milestone[]): number {
  return progressPercent(planProgress(milestones));
}

/**
 * Returns a human-readable string showing deliverable completion progress.
 *
 * @param milestone - Milestone with deliverables
 * @returns The ratio as the plan summary words it, like "3 of 5 deliverables"
 */
export function getDeliverableProgress(milestone: Milestone): string {
  const done = milestone.deliverables.filter(d => d.done).length;
  const total = milestone.deliverables.length;
  return deliverableRatioText({ done, total });
}

/**
 * Returns a human-readable reason why a milestone is blocked.
 *
 * Looks up dependency titles from the full milestone list.
 *
 * @param milestone - The blocked milestone
 * @param allMilestones - All milestones for dependency lookup
 * @returns Blocked reason string, or empty string if not blocked
 */
export function getBlockedReason(milestone: Milestone, allMilestones: Milestone[]): string {
  if (milestone.status !== 'blocked' || !milestone.dependsOn || milestone.dependsOn.length === 0) {
    return '';
  }

  const incompleteDeps = milestone.dependsOn
    .map(depId => allMilestones.find(m => m.id === depId))
    .filter((m): m is Milestone => m !== undefined && m.status !== 'completed');

  if (incompleteDeps.length === 0) {
    return '';
  }

  const depNames = incompleteDeps.map(m => m.title).join(', ');
  return format(
    t({
      comment: 'depNames: comma-separated titles of the unfinished milestones it depends on',
    })`Blocked by: ${depNames}`,
  );
}

/**
 * Sorts milestones by dependency order (topological sort).
 *
 * Milestones with no dependencies come first, then milestones that depend
 * on earlier ones. Within the same dependency level, sort by status priority.
 *
 * Returns a new array; does not mutate the input.
 *
 * @param milestones - Array of milestones to sort
 * @returns New sorted array
 */
export function sortByDependency(milestones: Milestone[]): Milestone[] {
  const result: Milestone[] = [];
  const visited = new Set<string>();
  const milestoneMap = new Map<string, Milestone>();

  for (const m of milestones) {
    milestoneMap.set(m.id, m);
  }

  function visit(milestone: Milestone): void {
    if (visited.has(milestone.id)) {
      return;
    }
    visited.add(milestone.id);

    // Visit dependencies first
    if (milestone.dependsOn) {
      for (const depId of milestone.dependsOn) {
        const dep = milestoneMap.get(depId);
        if (dep) {
          visit(dep);
        }
      }
    }

    result.push(milestone);
  }

  // Sort by status priority first to get deterministic ordering for unrelated milestones
  const sorted = [...milestones].sort(
    (a, b) => STATUS_PRIORITY[a.status] - STATUS_PRIORITY[b.status],
  );

  for (const milestone of sorted) {
    visit(milestone);
  }

  return result;
}
