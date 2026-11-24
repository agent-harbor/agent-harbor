/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Milestone Progress ViewModel Tests
 *
 * Comprehensive test suite for the milestone progress ViewModel covering:
 * - Helper functions: getStatusIcon, getStatusColor, formatDeliverableCounts, formatVerificationCounts
 * - VM class: progressPercent, progressText, progressSummary, planProgress, currentMilestoneLabel, milestoneItems, hasData
 * - Edge cases: null data, empty files array, single milestone, all completed, mixed statuses
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  MilestoneProgressVM,
  getStatusIcon,
  getStatusColor,
  formatDeliverableCounts,
  formatVerificationCounts,
} from '@agent-harbor/webui-shared/viewmodel/milestone-progress-vm';
import type { MilestoneProgressResponse } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

function createResponse(overrides?: Partial<MilestoneProgressResponse>): MilestoneProgressResponse {
  return {
    taskId: 'task-test',
    files: [],
    pendingFeedback: [],
    ...overrides,
  };
}

function createFileWithMilestones(
  milestones: Array<{
    id: string;
    title: string;
    status: string;
    deliverablesDone?: number;
    deliverablesTotal?: number;
    passing?: number;
    failing?: number;
    pending?: number;
  }>,
  opts?: {
    currentMilestone?: string;
    title?: string;
  },
) {
  const completed = milestones.filter(m => m.status === 'completed').length;
  const total = milestones.length;
  const percent = total > 0 ? Math.round((completed / total) * 100) : 0;
  const currentMs = milestones.find(m => m.id === opts?.currentMilestone);

  return {
    path: 'specs/test.milestones.org',
    title: opts?.title ?? 'Test Milestones',
    ...(opts?.currentMilestone != null ? { currentMilestone: opts.currentMilestone } : {}),
    status: completed === total ? 'completed' : 'in_progress',
    milestones: milestones.map(m => ({
      id: m.id,
      title: m.title,
      status: m.status,
      deliverables: { done: m.deliverablesDone ?? 0, total: m.deliverablesTotal ?? 0 },
      verifications: { passing: m.passing ?? 0, failing: m.failing ?? 0, pending: m.pending ?? 0 },
    })),
    summary: {
      totalMilestones: total,
      completedMilestones: completed,
      progressPercent: percent,
      ...(currentMs ? { currentMilestoneTitle: currentMs.title } : {}),
    },
  };
}

// =============================================================================
// Helper Function Tests
// =============================================================================

describe('Milestone Progress ViewModel Tests', () => {
  describe('getStatusIcon', () => {
    it('test_milestone_progress_vm_status_icons: returns correct icons for all statuses', () => {
      expect(getStatusIcon('completed')).toBe('\u2713');
      expect(getStatusIcon('in_progress')).toBe('\u2192');
      expect(getStatusIcon('planned')).toBe('\u25CB');
      expect(getStatusIcon('blocked')).toBe('\u2715');
    });

    it('returns planned icon for unknown status', () => {
      expect(getStatusIcon('unknown')).toBe('\u25CB');
      expect(getStatusIcon('')).toBe('\u25CB');
    });
  });

  describe('getStatusColor', () => {
    it('returns correct Tailwind border classes for all statuses', () => {
      expect(getStatusColor('completed')).toBe('border-status-success');
      expect(getStatusColor('in_progress')).toBe('border-brand-primary');
      expect(getStatusColor('planned')).toBe('border-bdr-interactive');
      expect(getStatusColor('blocked')).toBe('border-status-error');
    });

    it('returns gray border for unknown status', () => {
      expect(getStatusColor('unknown')).toBe('border-bdr-interactive');
    });
  });

  describe('formatDeliverableCounts', () => {
    it('formats done/total correctly', () => {
      expect(formatDeliverableCounts(3, 7)).toBe('3/7 deliverables');
      expect(formatDeliverableCounts(0, 0)).toBe('0/0 deliverables');
      expect(formatDeliverableCounts(5, 5)).toBe('5/5 deliverables');
    });
  });

  describe('formatVerificationCounts', () => {
    it('formats all counts when all are non-zero', () => {
      expect(formatVerificationCounts(2, 1, 3)).toBe('2 passing, 1 failing, 3 pending');
    });

    it('omits zero counts', () => {
      expect(formatVerificationCounts(5, 0, 0)).toBe('5 passing');
      expect(formatVerificationCounts(0, 2, 0)).toBe('2 failing');
      expect(formatVerificationCounts(0, 0, 4)).toBe('4 pending');
      expect(formatVerificationCounts(3, 0, 1)).toBe('3 passing, 1 pending');
    });

    it('returns "no tests" when all counts are zero', () => {
      expect(formatVerificationCounts(0, 0, 0)).toBe('no tests');
    });
  });

  // ===========================================================================
  // VM Class Tests
  // ===========================================================================

  describe('MilestoneProgressVM', () => {
    describe('null / empty data', () => {
      it('test_milestone_progress_vm_empty_files: handles null data', () => {
        const vm = new MilestoneProgressVM(null);
        expect(vm.hasData).toBe(false);
        expect(vm.progressPercent).toBe(0);
        expect(vm.progressText).toBe('0/0 milestones');
        expect(vm.currentMilestoneLabel).toBeNull();
        expect(vm.milestoneItems).toEqual([]);
        expect(vm.files).toEqual([]);
      });

      it('handles empty files array', () => {
        const vm = new MilestoneProgressVM(createResponse());
        expect(vm.hasData).toBe(false);
        expect(vm.progressPercent).toBe(0);
        expect(vm.progressText).toBe('0/0 milestones');
        expect(vm.currentMilestoneLabel).toBeNull();
        expect(vm.milestoneItems).toEqual([]);
      });
    });

    describe('progressPercent', () => {
      it("counts the primary file's deliverables, not its completed milestones", () => {
        // 9 of 19 deliverables checked and no milestone completed is 47 %, not 0 %.
        const file = createFileWithMilestones([
          {
            id: 'M0',
            title: 'A',
            status: 'in_progress',
            deliverablesDone: 6,
            deliverablesTotal: 7,
          },
          {
            id: 'M1',
            title: 'B',
            status: 'in_progress',
            deliverablesDone: 3,
            deliverablesTotal: 6,
          },
          { id: 'M2', title: 'C', status: 'planned', deliverablesDone: 0, deliverablesTotal: 6 },
        ]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.progressPercent).toBe(47);
        expect(vm.progressText).toBe('9/19 deliverables');
        expect(vm.progressSummary).toBe('9 of 19 deliverables · 0 of 3 milestones');
      });

      it('test_milestone_progress_vm_percent: falls back to completed milestones without deliverables', () => {
        const file = createFileWithMilestones([
          { id: 'M0', title: 'Done', status: 'completed' },
          { id: 'M1', title: 'WIP', status: 'in_progress' },
          { id: 'M2', title: 'Todo', status: 'planned' },
        ]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.progressPercent).toBe(33);
      });

      it('returns 100 when all milestones are completed', () => {
        const file = createFileWithMilestones([
          { id: 'M0', title: 'A', status: 'completed' },
          { id: 'M1', title: 'B', status: 'completed' },
        ]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.progressPercent).toBe(100);
      });
    });

    describe('progressText', () => {
      it('formats completed/total milestones', () => {
        const file = createFileWithMilestones([
          { id: 'M0', title: 'A', status: 'completed' },
          { id: 'M1', title: 'B', status: 'completed' },
          { id: 'M2', title: 'C', status: 'planned' },
          { id: 'M3', title: 'D', status: 'planned' },
          { id: 'M4', title: 'E', status: 'planned' },
        ]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.progressText).toBe('2/5 milestones');
        expect(vm.progressSummary).toBe('2 of 5 milestones');
      });
    });

    describe('currentMilestoneLabel', () => {
      it('test_milestone_progress_vm_current_label: formats label with deliverable counts', () => {
        const file = createFileWithMilestones(
          [
            {
              id: 'M0',
              title: 'Setup',
              status: 'completed',
              deliverablesDone: 5,
              deliverablesTotal: 5,
            },
            {
              id: 'M1',
              title: 'Core Implementation',
              status: 'in_progress',
              deliverablesDone: 3,
              deliverablesTotal: 7,
            },
          ],
          { currentMilestone: 'M1' },
        );
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.currentMilestoneLabel).toBe('M1: Core Implementation (3/7 deliverables)');
      });

      it('returns null when no current milestone is set', () => {
        const file = createFileWithMilestones([{ id: 'M0', title: 'A', status: 'completed' }]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.currentMilestoneLabel).toBeNull();
      });

      it('falls back to summary title when milestone ID not found in list', () => {
        const file = createFileWithMilestones([{ id: 'M0', title: 'A', status: 'completed' }], {
          currentMilestone: 'M99',
        });
        // The summary won't have a currentMilestoneTitle since M99 isn't in milestones
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        expect(vm.currentMilestoneLabel).toBe('M99');
      });
    });

    describe('milestoneItems', () => {
      it('formats milestone items with all fields', () => {
        const file = createFileWithMilestones([
          {
            id: 'M0',
            title: 'Setup',
            status: 'completed',
            deliverablesDone: 4,
            deliverablesTotal: 4,
            passing: 3,
            failing: 0,
            pending: 0,
          },
          {
            id: 'M1',
            title: 'Build',
            status: 'blocked',
            deliverablesDone: 1,
            deliverablesTotal: 5,
            passing: 0,
            failing: 2,
            pending: 1,
          },
        ]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        const items = vm.milestoneItems;

        expect(items).toHaveLength(2);

        expect(items[0]!.id).toBe('M0');
        expect(items[0]!.statusIcon).toBe('\u2713');
        expect(items[0]!.statusColor).toBe('border-status-success');
        expect(items[0]!.deliverableText).toBe('4/4 deliverables');
        expect(items[0]!.verificationText).toBe('3 passing');

        expect(items[1]!.id).toBe('M1');
        expect(items[1]!.statusIcon).toBe('\u2715');
        expect(items[1]!.statusColor).toBe('border-status-error');
        expect(items[1]!.deliverableText).toBe('1/5 deliverables');
        expect(items[1]!.verificationText).toBe('2 failing, 1 pending');
      });

      it('returns empty array for no files', () => {
        const vm = new MilestoneProgressVM(null);
        expect(vm.milestoneItems).toEqual([]);
      });
    });

    describe('hasData', () => {
      it('is false for null', () => {
        expect(new MilestoneProgressVM(null).hasData).toBe(false);
      });

      it('is false for empty files', () => {
        expect(new MilestoneProgressVM(createResponse()).hasData).toBe(false);
      });

      it('is true when files exist', () => {
        const file = createFileWithMilestones([{ id: 'M0', title: 'A', status: 'planned' }]);
        expect(new MilestoneProgressVM(createResponse({ files: [file] })).hasData).toBe(true);
      });

      it('ignores empty milestone files and prioritizes active progress', () => {
        const emptyFile = {
          ...createFileWithMilestones([], { title: 'Platform Analytics Milestones' }),
          path: 'platform/specs/Platform-Analytics.milestones.org',
        };
        const completedFile = {
          ...createFileWithMilestones(
            [
              { id: 'M0', title: 'Done', status: 'completed' },
              { id: 'M1', title: 'Also Done', status: 'completed' },
            ],
            { title: 'Completed Dependency Milestones' },
          ),
          path: 'platform/specs/Platform-Commercial.milestones.org',
        };
        const activeFile = {
          ...createFileWithMilestones(
            [
              { id: 'M0', title: 'Done', status: 'completed' },
              { id: 'M1', title: 'Campaign Work', status: 'in_progress' },
            ],
            { title: 'Issue Fixing Campaign Milestones', currentMilestone: 'M1' },
          ),
          path: 'specs/Issue-Fixing.milestones.org',
        };

        const vm = new MilestoneProgressVM(
          createResponse({ files: [emptyFile, completedFile, activeFile] }),
        );

        expect(vm.hasData).toBe(true);
        expect(vm.files.map(file => file.title)).toEqual(['Issue Fixing Campaign Milestones']);
        expect(vm.progressText).toBe('1/2 milestones');
        expect(vm.currentMilestoneLabel).toBe('M1: Campaign Work (0/0 deliverables)');
      });
    });

    describe('mixed statuses', () => {
      it('handles all four status types together', () => {
        const file = createFileWithMilestones([
          { id: 'M0', title: 'Done', status: 'completed' },
          { id: 'M1', title: 'Active', status: 'in_progress' },
          { id: 'M2', title: 'Stuck', status: 'blocked' },
          { id: 'M3', title: 'Future', status: 'planned' },
        ]);
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));
        const items = vm.milestoneItems;

        expect(items).toHaveLength(4);
        expect(items.map(i => i.statusIcon)).toEqual(['\u2713', '\u2192', '\u2715', '\u25CB']);
        expect(items.map(i => i.statusColor)).toEqual([
          'border-status-success',
          'border-brand-primary',
          'border-status-error',
          'border-bdr-interactive',
        ]);
      });
    });

    describe('single milestone', () => {
      it('works correctly with exactly one milestone', () => {
        const file = createFileWithMilestones(
          [
            {
              id: 'M0',
              title: 'Only One',
              status: 'in_progress',
              deliverablesDone: 2,
              deliverablesTotal: 3,
              passing: 1,
              failing: 0,
              pending: 1,
            },
          ],
          { currentMilestone: 'M0' },
        );
        const vm = new MilestoneProgressVM(createResponse({ files: [file] }));

        expect(vm.hasData).toBe(true);
        // The deliverables count (the operator, 2026-11-24), not the milestones.
        expect(vm.progressPercent).toBe(67);
        expect(vm.progressText).toBe('2/3 deliverables');
        expect(vm.progressSummary).toBe('2 of 3 deliverables · 0 of 1 milestone');
        expect(vm.planProgress).toEqual({
          milestones: { done: 0, total: 1 },
          deliverables: { done: 2, total: 3 },
        });
        expect(vm.currentMilestoneLabel).toBe('M0: Only One (2/3 deliverables)');
        expect(vm.milestoneItems).toHaveLength(1);
      });
    });
  });
});
