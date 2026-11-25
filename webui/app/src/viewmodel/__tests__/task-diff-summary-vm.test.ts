/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Diff Summary ViewModel Tests
 *
 * Pure unit tests for the TaskDiffSummaryVM class and helper functions.
 * Tests cover formatting, edge cases, and null data handling.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  TaskDiffSummaryVM,
  formatDiffSummary,
  formatLineCount,
} from '@agent-harbor/webui-shared/viewmodel/task-diff-summary-vm';
import type { TaskDiffResponse } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

function createDiffResponse(overrides?: Partial<TaskDiffResponse>): TaskDiffResponse {
  return {
    taskId: 'task-1',
    workspacePath: '/workspace',
    diff: 'diff --git a/foo.rs b/foo.rs\n...',
    stat: ' src/foo.rs | 5 +++--\n 1 file changed, 3 insertions(+), 2 deletions(-)',
    filesChanged: 1,
    linesAdded: 3,
    linesRemoved: 2,
    untrackedFiles: [],
    ...overrides,
  };
}

// =============================================================================
// formatDiffSummary
// =============================================================================

describe('formatDiffSummary', () => {
  it('formats a single file change', () => {
    expect(formatDiffSummary(1, 10, 5)).toBe('1 file changed, +10 -5');
  });

  it('formats multiple files changed', () => {
    expect(formatDiffSummary(4, 120, 45)).toBe('4 files changed, +120 -45');
  });

  it('returns "No changes" for all zeros', () => {
    expect(formatDiffSummary(0, 0, 0)).toBe('No changes');
  });

  it('handles zero additions', () => {
    expect(formatDiffSummary(2, 0, 30)).toBe('2 files changed, +0 -30');
  });

  it('handles zero removals', () => {
    expect(formatDiffSummary(3, 50, 0)).toBe('3 files changed, +50 -0');
  });

  it('handles large numbers', () => {
    expect(formatDiffSummary(100, 5000, 3000)).toBe('100 files changed, +5000 -3000');
  });
});

// =============================================================================
// formatLineCount
// =============================================================================

describe('formatLineCount', () => {
  it('formats added lines with + prefix', () => {
    expect(formatLineCount(42, 'added')).toBe('+42');
  });

  it('formats removed lines with - prefix', () => {
    expect(formatLineCount(18, 'removed')).toBe('-18');
  });

  it('formats zero added lines', () => {
    expect(formatLineCount(0, 'added')).toBe('+0');
  });

  it('formats zero removed lines', () => {
    expect(formatLineCount(0, 'removed')).toBe('-0');
  });
});

// =============================================================================
// TaskDiffSummaryVM
// =============================================================================

describe('TaskDiffSummaryVM', () => {
  describe('with sample data', () => {
    it('reports hasChanges as true', () => {
      const vm = new TaskDiffSummaryVM(createDiffResponse());
      expect(vm.hasChanges).toBe(true);
    });

    it('returns correct filesChanged', () => {
      const vm = new TaskDiffSummaryVM(createDiffResponse({ filesChanged: 7 }));
      expect(vm.filesChanged).toBe(7);
    });

    it('returns correct linesAdded', () => {
      const vm = new TaskDiffSummaryVM(createDiffResponse({ linesAdded: 200 }));
      expect(vm.linesAdded).toBe(200);
    });

    it('returns correct linesRemoved', () => {
      const vm = new TaskDiffSummaryVM(createDiffResponse({ linesRemoved: 50 }));
      expect(vm.linesRemoved).toBe(50);
    });

    it('formats summaryText correctly', () => {
      const vm = new TaskDiffSummaryVM(
        createDiffResponse({
          filesChanged: 4,
          linesAdded: 120,
          linesRemoved: 45,
        }),
      );
      expect(vm.summaryText).toBe('4 files changed, +120 -45');
    });

    it('returns stat text from response', () => {
      const vm = new TaskDiffSummaryVM(createDiffResponse({ stat: 'my stat text' }));
      expect(vm.statText).toBe('my stat text');
    });
  });

  describe('with null data', () => {
    it('reports hasChanges as false', () => {
      const vm = new TaskDiffSummaryVM(null);
      expect(vm.hasChanges).toBe(false);
    });

    it('returns 0 for filesChanged', () => {
      const vm = new TaskDiffSummaryVM(null);
      expect(vm.filesChanged).toBe(0);
    });

    it('returns 0 for linesAdded', () => {
      const vm = new TaskDiffSummaryVM(null);
      expect(vm.linesAdded).toBe(0);
    });

    it('returns 0 for linesRemoved', () => {
      const vm = new TaskDiffSummaryVM(null);
      expect(vm.linesRemoved).toBe(0);
    });

    it('returns "No diff data" for summaryText', () => {
      const vm = new TaskDiffSummaryVM(null);
      expect(vm.summaryText).toBe('No diff data');
    });

    it('returns empty string for statText', () => {
      const vm = new TaskDiffSummaryVM(null);
      expect(vm.statText).toBe('');
    });
  });

  describe('with zero changes', () => {
    it('reports hasChanges as false', () => {
      const vm = new TaskDiffSummaryVM(
        createDiffResponse({
          filesChanged: 0,
          linesAdded: 0,
          linesRemoved: 0,
        }),
      );
      expect(vm.hasChanges).toBe(false);
    });

    it('returns "No changes" for summaryText', () => {
      const vm = new TaskDiffSummaryVM(
        createDiffResponse({
          filesChanged: 0,
          linesAdded: 0,
          linesRemoved: 0,
        }),
      );
      expect(vm.summaryText).toBe('No changes');
    });
  });
});
