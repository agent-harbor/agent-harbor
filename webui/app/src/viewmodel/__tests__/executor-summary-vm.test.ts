/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Executor Summary ViewModel Tests
 *
 * Comprehensive test suite for the executor summary ViewModel covering:
 * - Count formatting
 * - OS badge color selection
 * - Availability status determination
 * - VM class with sample data and empty data
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  ExecutorSummaryVM,
  formatExecutorCount,
  getOsBadgeColor,
  getAvailabilityStatus,
  getOsLabel,
} from '@agent-harbor/webui-shared/viewmodel/executor-summary-vm';
import type { ExecutorSummaryResponse } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

function createSummary(overrides?: Partial<ExecutorSummaryResponse>): ExecutorSummaryResponse {
  return {
    total: 4,
    available: 3,
    byOs: {
      linux: { total: 2, available: 2 },
      macos: { total: 1, available: 1 },
      windows: { total: 1, available: 0 },
    },
    ...overrides,
  };
}

function createEmptySummary(): ExecutorSummaryResponse {
  return { total: 0, available: 0, byOs: {} };
}

function createSingleOsSummary(): ExecutorSummaryResponse {
  return {
    total: 3,
    available: 3,
    byOs: {
      linux: { total: 3, available: 3 },
    },
  };
}

function createAllUnavailableSummary(): ExecutorSummaryResponse {
  return {
    total: 3,
    available: 0,
    byOs: {
      linux: { total: 2, available: 0 },
      macos: { total: 1, available: 0 },
    },
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('Executor Summary ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('formatExecutorCount', () => {
    it('test_format_zero: formats zero executors', () => {
      expect(formatExecutorCount(0, 0)).toBe('No executors');
    });

    it('test_format_single: formats single executor', () => {
      expect(formatExecutorCount(1, 1)).toBe('1/1 executor');
    });

    it('test_format_multiple: formats multiple executors', () => {
      expect(formatExecutorCount(3, 4)).toBe('3/4 executors');
    });

    it('test_format_all_available: formats all available', () => {
      expect(formatExecutorCount(5, 5)).toBe('5/5 executors');
    });

    it('test_format_none_available: formats none available', () => {
      expect(formatExecutorCount(0, 3)).toBe('0/3 executors');
    });

    it('test_format_large_numbers: formats large numbers', () => {
      expect(formatExecutorCount(42, 100)).toBe('42/100 executors');
    });
  });

  describe('getOsBadgeColor', () => {
    it('test_color_all_available: returns cyan for all available', () => {
      expect(getOsBadgeColor(3, 3)).toBe('text-brand');
    });

    it('test_color_partial: returns yellow for partial availability', () => {
      expect(getOsBadgeColor(1, 3)).toBe('text-status-waiting-text');
    });

    it('test_color_none_available: returns red for none available', () => {
      expect(getOsBadgeColor(0, 3)).toBe('text-status-error-text');
    });

    it('test_color_empty: returns gray for empty', () => {
      expect(getOsBadgeColor(0, 0)).toBe('text-muted');
    });

    it('test_color_single_available: returns cyan for single available', () => {
      expect(getOsBadgeColor(1, 1)).toBe('text-brand');
    });
  });

  describe('getAvailabilityStatus', () => {
    it('test_status_empty: returns empty for zero total', () => {
      expect(getAvailabilityStatus(0, 0)).toBe('empty');
    });

    it('test_status_all_available: returns all_available when all are available', () => {
      expect(getAvailabilityStatus(5, 5)).toBe('all_available');
    });

    it('test_status_partial: returns partial when some are available', () => {
      expect(getAvailabilityStatus(3, 5)).toBe('partial');
    });

    it('test_status_none: returns none_available when none are available', () => {
      expect(getAvailabilityStatus(0, 5)).toBe('none_available');
    });

    it('test_status_single_available: returns all_available for single', () => {
      expect(getAvailabilityStatus(1, 1)).toBe('all_available');
    });

    it('test_status_single_unavailable: returns none_available for single unavailable', () => {
      expect(getAvailabilityStatus(0, 1)).toBe('none_available');
    });
  });

  describe('getOsLabel', () => {
    it('test_label_linux: returns Linux', () => {
      expect(getOsLabel('linux')).toBe('Linux');
    });

    it('test_label_macos: returns macOS', () => {
      expect(getOsLabel('macos')).toBe('macOS');
    });

    it('test_label_windows: returns Windows', () => {
      expect(getOsLabel('windows')).toBe('Windows');
    });

    it('test_label_unknown: capitalizes unknown OS', () => {
      expect(getOsLabel('freebsd')).toBe('Freebsd');
    });
  });

  // ===========================================================================
  // ViewModel Class Tests
  // ===========================================================================

  describe('ExecutorSummaryVM', () => {
    describe('Instantiation', () => {
      it('test_create_default: creates with null data', () => {
        const vm = new ExecutorSummaryVM();
        expect(vm.hasData).toBe(false);
        expect(vm.total).toBe(0);
        expect(vm.available).toBe(0);
      });

      it('test_create_with_data: creates with sample data', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        expect(vm.hasData).toBe(true);
        expect(vm.total).toBe(4);
        expect(vm.available).toBe(3);
      });

      it('test_create_empty: creates with empty data', () => {
        const vm = new ExecutorSummaryVM(createEmptySummary());
        expect(vm.hasData).toBe(true);
        expect(vm.total).toBe(0);
        expect(vm.isEmpty).toBe(true);
      });
    });

    describe('Count Text', () => {
      it('test_count_text_multi_os: formats multi-OS summary', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        expect(vm.countText).toBe('3/4 executors');
      });

      it('test_count_text_empty: formats empty summary', () => {
        const vm = new ExecutorSummaryVM(createEmptySummary());
        expect(vm.countText).toBe('No executors');
      });

      it('test_count_text_null: formats null data', () => {
        const vm = new ExecutorSummaryVM(null);
        expect(vm.countText).toBe('No executors');
      });

      it('test_count_text_single_os: formats single OS', () => {
        const vm = new ExecutorSummaryVM(createSingleOsSummary());
        expect(vm.countText).toBe('3/3 executors');
      });
    });

    describe('Availability Status', () => {
      it('test_all_available: detects all available', () => {
        const vm = new ExecutorSummaryVM(createSingleOsSummary());
        expect(vm.availabilityStatus).toBe('all_available');
        expect(vm.isAllAvailable).toBe(true);
        expect(vm.isNoneAvailable).toBe(false);
      });

      it('test_partial: detects partial availability', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        expect(vm.availabilityStatus).toBe('partial');
        expect(vm.isAllAvailable).toBe(false);
        expect(vm.isNoneAvailable).toBe(false);
      });

      it('test_none_available: detects none available', () => {
        const vm = new ExecutorSummaryVM(createAllUnavailableSummary());
        expect(vm.availabilityStatus).toBe('none_available');
        expect(vm.isNoneAvailable).toBe(true);
      });

      it('test_empty: detects empty fleet', () => {
        const vm = new ExecutorSummaryVM(createEmptySummary());
        expect(vm.availabilityStatus).toBe('empty');
        expect(vm.isEmpty).toBe(true);
      });
    });

    describe('Status Color', () => {
      it('test_color_all_available: cyan for all available', () => {
        const vm = new ExecutorSummaryVM(createSingleOsSummary());
        expect(vm.statusColor).toBe('text-brand');
      });

      it('test_color_partial: yellow for partial', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        expect(vm.statusColor).toBe('text-status-waiting-text');
      });

      it('test_color_none: red for none available', () => {
        const vm = new ExecutorSummaryVM(createAllUnavailableSummary());
        expect(vm.statusColor).toBe('text-status-error-text');
      });

      it('test_color_empty: gray for empty', () => {
        const vm = new ExecutorSummaryVM(createEmptySummary());
        expect(vm.statusColor).toBe('text-muted');
      });
    });

    describe('OS Badges', () => {
      it('test_badges_multi_os: returns sorted badges for multi-OS', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        const badges = vm.osBadges;
        expect(badges).toHaveLength(3);
        // Sorted alphabetically: linux, macos, windows
        expect(badges[0]!.os).toBe('linux');
        expect(badges[1]!.os).toBe('macos');
        expect(badges[2]!.os).toBe('windows');
      });

      it('test_badges_labels: returns correct labels', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        const badges = vm.osBadges;
        expect(badges[0]!.label).toBe('Linux');
        expect(badges[1]!.label).toBe('macOS');
        expect(badges[2]!.label).toBe('Windows');
      });

      it('test_badges_count_text: returns correct count text', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        const badges = vm.osBadges;
        expect(badges[0]!.countText).toBe('2/2');
        expect(badges[1]!.countText).toBe('1/1');
        expect(badges[2]!.countText).toBe('0/1');
      });

      it('test_badges_colors: returns correct colors', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        const badges = vm.osBadges;
        expect(badges[0]!.color).toBe('text-brand'); // linux: 2/2
        expect(badges[1]!.color).toBe('text-brand'); // macos: 1/1
        expect(badges[2]!.color).toBe('text-status-error-text'); // windows: 0/1
      });

      it('test_badges_empty: returns empty array for no data', () => {
        const vm = new ExecutorSummaryVM(null);
        expect(vm.osBadges).toHaveLength(0);
      });

      it('test_badges_empty_summary: returns empty array for empty summary', () => {
        const vm = new ExecutorSummaryVM(createEmptySummary());
        expect(vm.osBadges).toHaveLength(0);
      });

      it('test_badges_single_os: returns single badge', () => {
        const vm = new ExecutorSummaryVM(createSingleOsSummary());
        const badges = vm.osBadges;
        expect(badges).toHaveLength(1);
        expect(badges[0]!.os).toBe('linux');
        expect(badges[0]!.countText).toBe('3/3');
      });
    });

    describe('Update', () => {
      it('test_update_data: updates with new data', () => {
        const vm = new ExecutorSummaryVM(null);
        expect(vm.hasData).toBe(false);

        vm.update(createSummary());
        expect(vm.hasData).toBe(true);
        expect(vm.total).toBe(4);
      });

      it('test_update_to_null: updates to null', () => {
        const vm = new ExecutorSummaryVM(createSummary());
        expect(vm.hasData).toBe(true);

        vm.update(null);
        expect(vm.hasData).toBe(false);
      });
    });
  });
});

// =============================================================================
// Connected servers (DAPP-AREQ3, specs/Agent-Harbor-GUI.md)
// =============================================================================

describe('ExecutorSummaryVM server rows', () => {
  it('has no rows on a server connected to no other', () => {
    expect(new ExecutorSummaryVM(createSummary()).serverRows).toEqual([]);
  });

  it('shows each connected server with its count, and an unreachable one as such', () => {
    const vm = new ExecutorSummaryVM(
      createSummary({
        total: 9,
        available: 7,
        servers: [
          { server: 'hub', total: 9, available: 7, byOs: {} },
          { server: 'old-hub', total: 0, available: 0, byOs: {}, error: 'no answer within 3 s' },
        ],
      }),
    );
    expect(vm.countText).toBe('7/9 executors');
    expect(vm.serverRows).toEqual([
      { server: 'hub', countText: '7/9', error: null, color: 'text-status-waiting-text' },
      {
        server: 'old-hub',
        countText: 'unreachable',
        error: 'no answer within 3 s',
        color: 'text-status-error-text',
      },
    ]);
  });

  it('does not claim "No executors" when a connected server could not be asked', () => {
    const vm = new ExecutorSummaryVM(
      createSummary({
        total: 0,
        available: 0,
        servers: [
          { server: 'hub', total: 0, available: 0, byOs: {}, error: 'the server is offline' },
        ],
      }),
    );
    expect(vm.countText).toBe('No executors (1 server unreachable)');
  });
});
