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
 * calculateProgress(milestones);           // 60
 * getDeliverableProgress(milestone);       // '3/5'
 * getBlockedReason(milestone, all);        // 'Blocked by: User Authentication'
 * sortByDependency(milestones);            // topologically sorted
 * ```
 */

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

/**
 * Calculates overall progress as a percentage (0-100): each milestone counts
 * equally, a completed one in full and any other by the share of its
 * deliverables done, so the figure agrees with the deliverable counts the
 * tracker lists under it (9 of 19 done is never "0 %").
 *
 * @param milestones - Array of milestones
 * @returns Progress percentage (0-100)
 */
export function calculateProgress(milestones: Milestone[]): number {
  if (milestones.length === 0) {
    return 0;
  }

  const done = milestones.reduce((sum, m) => {
    if (m.status === 'completed') return sum + 1;
    const total = m.deliverables.length;
    return total === 0 ? sum : sum + m.deliverables.filter(d => d.done).length / total;
  }, 0);
  return Math.round((done / milestones.length) * 100);
}

/**
 * Returns a human-readable string showing deliverable completion progress.
 *
 * @param milestone - Milestone with deliverables
 * @returns Progress string like "3/5"
 */
export function getDeliverableProgress(milestone: Milestone): string {
  const done = milestone.deliverables.filter(d => d.done).length;
  return `${done}/${milestone.deliverables.length}`;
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
  return `Blocked by: ${depNames}`;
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
