/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Milestone Tracking ViewModel Tests
 *
 * Comprehensive test suite for milestone ViewModel functions:
 * - getMilestoneStatusIcon: icon mapping for milestone statuses
 * - getMilestoneStatusColor: color mapping for milestone statuses
 * - calculateProgress, planProgress, sumPlanProgress, progressFraction, progressText:
 *   overall progress (deliverables, else milestones) and its two ratios
 * - getDeliverableProgress: deliverable completion display
 * - getBlockedReason: blocked reason resolution
 * - sortByDependency: topological sorting by dependencies
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getMilestoneStatusIcon,
  getMilestoneStatusColor,
  calculateProgress,
  planProgress,
  progressFraction,
  progressText,
  sumPlanProgress,
  getDeliverableProgress,
  getBlockedReason,
  sortByDependency,
  type Milestone,
  ALL_MILESTONE_STATUSES,
} from '@agent-harbor/webui-shared/viewmodel/milestone-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createMilestone(overrides?: Partial<Milestone>): Milestone {
  return {
    id: 'm-1',
    title: 'Test Milestone',
    status: 'planned',
    deliverables: [
      { text: 'Task A', done: false },
      { text: 'Task B', done: false },
    ],
    ...overrides,
  };
}

const platformMilestones: Milestone[] = [
  createMilestone({
    id: 'm0',
    title: 'Platform Architecture',
    status: 'completed',
    completedAt: '2025-06-15T10:00:00Z',
    deliverables: [
      { text: 'Design system architecture', done: true },
      { text: 'Set up CI/CD pipeline', done: true },
      { text: 'Define API contracts', done: true },
    ],
  }),
  createMilestone({
    id: 'm1',
    title: 'User Authentication',
    status: 'completed',
    completedAt: '2025-08-01T10:00:00Z',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Implement OAuth provider', done: true },
      { text: 'Add session management', done: true },
    ],
  }),
  createMilestone({
    id: 'm2',
    title: 'Authentication UI',
    status: 'completed',
    completedAt: '2025-09-15T10:00:00Z',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Login page', done: true },
      { text: 'Registration flow', done: true },
      { text: 'Password reset', done: true },
    ],
  }),
  createMilestone({
    id: 'm3',
    title: 'Platform Shell',
    status: 'in_progress',
    dependsOn: ['m0'],
    deliverables: [
      { text: 'Navigation layout', done: true },
      { text: 'Dashboard skeleton', done: true },
      { text: 'Settings panel', done: false },
      { text: 'Notification system', done: false },
    ],
  }),
  createMilestone({
    id: 'm4',
    title: 'Team Management',
    status: 'blocked',
    dependsOn: ['m1'],
    deliverables: [
      { text: 'Team CRUD operations', done: false },
      { text: 'Role assignment', done: false },
      { text: 'Invitation flow', done: false },
    ],
  }),
];

// =============================================================================
// getMilestoneStatusIcon
// =============================================================================

describe('getMilestoneStatusIcon', () => {
  it('returns circle for planned', () => {
    expect(getMilestoneStatusIcon('planned')).toBe('circle');
  });

  it('returns clock for in_progress', () => {
    expect(getMilestoneStatusIcon('in_progress')).toBe('clock');
  });

  it('returns check-circle for completed', () => {
    expect(getMilestoneStatusIcon('completed')).toBe('check-circle');
  });

  it('returns x-circle for blocked', () => {
    expect(getMilestoneStatusIcon('blocked')).toBe('x-circle');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_MILESTONE_STATUSES) {
      expect(getMilestoneStatusIcon(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// getMilestoneStatusColor
// =============================================================================

describe('getMilestoneStatusColor', () => {
  it('returns muted for planned', () => {
    expect(getMilestoneStatusColor('planned')).toBe('muted');
  });

  it('returns info for in_progress', () => {
    expect(getMilestoneStatusColor('in_progress')).toBe('info');
  });

  it('returns success for completed', () => {
    expect(getMilestoneStatusColor('completed')).toBe('success');
  });

  it('returns error for blocked', () => {
    expect(getMilestoneStatusColor('blocked')).toBe('error');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_MILESTONE_STATUSES) {
      expect(getMilestoneStatusColor(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// calculateProgress
// =============================================================================

describe('calculateProgress', () => {
  // The share of deliverables checked (the operator, 2026-11-24: "We can
  // count the deliverables for the circles"); milestones only without any.
  it('returns 0 for empty array', () => {
    expect(calculateProgress([])).toBe(0);
  });

  it('returns 0 when no deliverable is checked', () => {
    const milestones = [
      createMilestone({ status: 'planned' }),
      createMilestone({ status: 'in_progress' }),
    ];
    expect(calculateProgress(milestones)).toBe(0);
  });

  it('returns 100 when every deliverable is checked', () => {
    const done = [
      { text: 'A', done: true },
      { text: 'B', done: true },
    ];
    const milestones = [
      createMilestone({ status: 'completed', deliverables: done }),
      createMilestone({ status: 'in_progress', deliverables: done }),
    ];
    expect(calculateProgress(milestones)).toBe(100);
  });

  it('counts deliverables, not milestones', () => {
    // 3 of 5 milestones completed, 10 of 15 deliverables checked.
    expect(calculateProgress(platformMilestones)).toBe(67);
  });

  it('is not 0 % while deliverables are checked and no milestone is completed', () => {
    const milestones = [
      createMilestone({
        status: 'in_progress',
        deliverables: [
          { text: 'A', done: true },
          { text: 'B', done: true },
          { text: 'C', done: false },
        ],
      }),
      createMilestone({ status: 'planned' }),
    ];
    expect(calculateProgress(milestones)).toBe(40); // 2 of 5
  });

  it('falls back to completed milestones when no milestone lists a deliverable', () => {
    const milestones = [
      createMilestone({ status: 'completed', deliverables: [] }),
      createMilestone({ status: 'planned', deliverables: [] }),
      createMilestone({ status: 'planned', deliverables: [] }),
    ];
    expect(calculateProgress(milestones)).toBe(33); // 1/3 = 33.33...
  });

  it('never reads 100 before everything is done, nor 0 once something is', () => {
    const many = (done: number, total: number) => [
      createMilestone({
        deliverables: Array.from({ length: total }, (_, i) => ({ text: `${i}`, done: i < done })),
      }),
    ];
    expect(calculateProgress(many(199, 200))).toBe(99);
    expect(calculateProgress(many(1, 300))).toBe(1);
  });
});

// =============================================================================
// planProgress, sumPlanProgress, progressFraction, progressText
// =============================================================================

describe('planProgress', () => {
  it('counts completed milestones and checked deliverables', () => {
    expect(planProgress(platformMilestones)).toEqual({
      milestones: { done: 3, total: 5 },
      deliverables: { done: 10, total: 15 },
    });
  });

  it('has no deliverables when no milestone lists one', () => {
    expect(planProgress([createMilestone({ status: 'completed', deliverables: [] })])).toEqual({
      milestones: { done: 1, total: 1 },
    });
  });
});

describe('sumPlanProgress', () => {
  it('is null for no plans', () => {
    expect(sumPlanProgress([])).toBeNull();
  });

  it('sums milestones and deliverables', () => {
    expect(
      sumPlanProgress([
        { milestones: { done: 9, total: 19 }, deliverables: { done: 71, total: 132 } },
        { milestones: { done: 12, total: 16 }, deliverables: { done: 58, total: 70 } },
      ]),
    ).toEqual({
      milestones: { done: 21, total: 35 },
      deliverables: { done: 129, total: 202 },
    });
  });

  it('drops the deliverables when one plan does not know them', () => {
    expect(
      sumPlanProgress([
        { milestones: { done: 9, total: 19 }, deliverables: { done: 71, total: 132 } },
        { milestones: { done: 2, total: 7 } },
      ]),
    ).toEqual({ milestones: { done: 11, total: 26 } });
  });
});

describe('progressFraction', () => {
  it('reads the deliverables when known', () => {
    expect(
      progressFraction({ milestones: { done: 0, total: 3 }, deliverables: { done: 9, total: 19 } }),
    ).toBeCloseTo(9 / 19);
  });

  it('reads the milestones when the deliverables are not known', () => {
    expect(progressFraction({ milestones: { done: 2, total: 5 } })).toBeCloseTo(0.4);
    expect(
      progressFraction({ milestones: { done: 2, total: 5 }, deliverables: { done: 0, total: 0 } }),
    ).toBeCloseTo(0.4);
  });

  it('is 0 (an empty arc) for a plan with neither', () => {
    expect(progressFraction({ milestones: { done: 0, total: 0 } })).toBe(0);
  });
});

describe('progressText', () => {
  it('prints both ratios', () => {
    expect(
      progressText({ milestones: { done: 0, total: 3 }, deliverables: { done: 9, total: 19 } }),
    ).toBe('9 of 19 deliverables · 0 of 3 milestones');
    expect(
      progressText({ milestones: { done: 1, total: 1 }, deliverables: { done: 1, total: 1 } }),
    ).toBe('1 of 1 deliverable · 1 of 1 milestone');
  });

  it('prints the milestones alone when the deliverables are not known', () => {
    expect(progressText({ milestones: { done: 2, total: 5 } })).toBe('2 of 5 milestones');
  });

  it('prints what calculateProgress counts for a plan', () => {
    expect(progressText(planProgress(platformMilestones))).toBe(
      '10 of 15 deliverables · 3 of 5 milestones',
    );
  });
});

// =============================================================================
// getDeliverableProgress
// =============================================================================

describe('getDeliverableProgress', () => {
  it('shows 0 done out of total', () => {
    const milestone = createMilestone({
      deliverables: [
        { text: 'A', done: false },
        { text: 'B', done: false },
      ],
    });
    expect(getDeliverableProgress(milestone)).toBe('0 of 2 deliverables');
  });

  it('shows all done', () => {
    const milestone = createMilestone({
      deliverables: [
        { text: 'A', done: true },
        { text: 'B', done: true },
      ],
    });
    expect(getDeliverableProgress(milestone)).toBe('2 of 2 deliverables');
  });

  it('shows partial progress', () => {
    const milestone = platformMilestones[3]!; // Platform Shell: 2/4
    expect(getDeliverableProgress(milestone)).toBe('2 of 4 deliverables');
  });

  it('handles empty deliverables', () => {
    const milestone = createMilestone({ deliverables: [] });
    expect(getDeliverableProgress(milestone)).toBe('0 of 0 deliverables');
  });
});

// =============================================================================
// getBlockedReason
// =============================================================================

describe('getBlockedReason', () => {
  it('returns empty string for non-blocked milestone', () => {
    const milestone = createMilestone({ status: 'planned' });
    expect(getBlockedReason(milestone, platformMilestones)).toBe('');
  });

  it('returns blocked reason with dependency title', () => {
    // m4 depends on m1, but m1 is completed so the function checks incomplete deps
    // Let's create a case where the dependency is not completed
    const milestones = [
      createMilestone({ id: 'dep-1', title: 'Prerequisite', status: 'in_progress' }),
      createMilestone({
        id: 'blocked-1',
        title: 'Blocked One',
        status: 'blocked',
        dependsOn: ['dep-1'],
      }),
    ];
    const result = getBlockedReason(milestones[1]!, milestones);
    expect(result).toBe('Blocked by: Prerequisite');
  });

  it('returns empty string when all dependencies are completed', () => {
    const result = getBlockedReason(platformMilestones[4]!, platformMilestones);
    // m4 depends on m1, which is completed
    expect(result).toBe('');
  });

  it('lists multiple incomplete dependencies', () => {
    const milestones = [
      createMilestone({ id: 'dep-a', title: 'First Dep', status: 'in_progress' }),
      createMilestone({ id: 'dep-b', title: 'Second Dep', status: 'planned' }),
      createMilestone({
        id: 'blocked-1',
        title: 'Blocked',
        status: 'blocked',
        dependsOn: ['dep-a', 'dep-b'],
      }),
    ];
    const result = getBlockedReason(milestones[2]!, milestones);
    expect(result).toBe('Blocked by: First Dep, Second Dep');
  });

  it('returns empty string for milestone without dependsOn', () => {
    const milestone = createMilestone({ status: 'blocked' });
    expect(getBlockedReason(milestone, platformMilestones)).toBe('');
  });
});

// =============================================================================
// sortByDependency
// =============================================================================

describe('sortByDependency', () => {
  it('returns empty array for empty input', () => {
    expect(sortByDependency([])).toEqual([]);
  });

  it('places dependencies before dependents', () => {
    const sorted = sortByDependency(platformMilestones);
    const ids = sorted.map(m => m.id);
    // m0 should come before m1, m2, m3
    expect(ids.indexOf('m0')).toBeLessThan(ids.indexOf('m1'));
    expect(ids.indexOf('m0')).toBeLessThan(ids.indexOf('m3'));
    // m1 should come before m2 and m4
    expect(ids.indexOf('m1')).toBeLessThan(ids.indexOf('m2'));
    expect(ids.indexOf('m1')).toBeLessThan(ids.indexOf('m4'));
  });

  it('does not mutate the original array', () => {
    const original = [...platformMilestones];
    sortByDependency(platformMilestones);
    expect(platformMilestones.map(m => m.id)).toEqual(original.map(m => m.id));
  });

  it('handles milestones with no dependencies', () => {
    const milestones = [
      createMilestone({ id: 'a', title: 'A', status: 'planned' }),
      createMilestone({ id: 'b', title: 'B', status: 'completed' }),
    ];
    const sorted = sortByDependency(milestones);
    expect(sorted).toHaveLength(2);
  });

  it('handles single milestone', () => {
    const milestones = [createMilestone()];
    const sorted = sortByDependency(milestones);
    expect(sorted).toHaveLength(1);
  });
});
