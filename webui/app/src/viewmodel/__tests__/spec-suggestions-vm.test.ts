/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spec Suggestions ViewModel Tests
 *
 * Comprehensive test suite for the spec suggestions ViewModel covering:
 * - Helper functions: isEffectivelySelected, nextSelectionState, formatRelevanceLabel
 * - VM construction and initial state
 * - setResults: sorting, threshold splitting, empty results
 * - cycleFileState: all state transitions for above/below threshold
 * - Override persistence: across setResults, dormant overrides, clearOverrides
 * - selectedFilePaths: correct filtering based on state and overrides
 * - Status transitions: idle/searching/results/error, isPanelVisible
 * - Edge cases: single result, threshold boundary, dynamic threshold
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  SpecSuggestionsVM,
  isEffectivelySelected,
  nextSelectionState,
  formatRelevanceLabel,
} from '@agent-harbor/webui-shared/viewmodel/spec-suggestions-vm';
import type { RankedResult } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

function createResult(overrides?: Partial<RankedResult>): RankedResult {
  return {
    document: {
      id: 'doc-1',
      sourcePath: 'specs/architecture.md',
      docType: 'spec',
      title: 'Architecture Overview',
      lastModified: '2026-04-01T00:00:00Z',
      tags: ['architecture'],
    },
    score: 0.85,
    snippet: 'The system uses a layered architecture...',
    matchType: 'semantic',
    ...overrides,
  };
}

function makeResult(path: string, score: number, title?: string): RankedResult {
  return createResult({
    document: {
      id: `doc-${path}`,
      sourcePath: path,
      docType: 'spec',
      title: title ?? path,
      lastModified: '2026-04-01T00:00:00Z',
      tags: [],
    },
    score,
  });
}

// =============================================================================
// Tests
// =============================================================================

describe('Spec Suggestions ViewModel Tests', () => {
  // ===========================================================================
  // Helper Function Tests
  // ===========================================================================

  describe('isEffectivelySelected', () => {
    it('test_auto_above_threshold: auto + above threshold is selected', () => {
      expect(isEffectivelySelected('auto', true)).toBe(true);
    });

    it('test_auto_below_threshold: auto + below threshold is not selected', () => {
      expect(isEffectivelySelected('auto', false)).toBe(false);
    });

    it('test_force_selected_above: force-selected is always selected', () => {
      expect(isEffectivelySelected('force-selected', true)).toBe(true);
    });

    it('test_force_selected_below: force-selected is selected even below threshold', () => {
      expect(isEffectivelySelected('force-selected', false)).toBe(true);
    });

    it('test_force_excluded_above: force-excluded is never selected', () => {
      expect(isEffectivelySelected('force-excluded', true)).toBe(false);
    });

    it('test_force_excluded_below: force-excluded is not selected even below threshold', () => {
      expect(isEffectivelySelected('force-excluded', false)).toBe(false);
    });
  });

  describe('nextSelectionState', () => {
    it('test_auto_above_to_excluded: auto + above threshold cycles to force-excluded', () => {
      expect(nextSelectionState('auto', true)).toBe('force-excluded');
    });

    it('test_auto_below_to_selected: auto + below threshold cycles to force-selected', () => {
      expect(nextSelectionState('auto', false)).toBe('force-selected');
    });

    it('test_force_selected_to_excluded: force-selected cycles to force-excluded', () => {
      expect(nextSelectionState('force-selected', true)).toBe('force-excluded');
      expect(nextSelectionState('force-selected', false)).toBe('force-excluded');
    });

    it('test_force_excluded_to_auto: force-excluded cycles to auto', () => {
      expect(nextSelectionState('force-excluded', true)).toBe('auto');
      expect(nextSelectionState('force-excluded', false)).toBe('auto');
    });
  });

  describe('formatRelevanceLabel', () => {
    it('test_high_score: returns high for >= 0.7', () => {
      expect(formatRelevanceLabel(0.7)).toBe('high');
      expect(formatRelevanceLabel(0.85)).toBe('high');
      expect(formatRelevanceLabel(1.0)).toBe('high');
    });

    it('test_medium_score: returns medium for >= 0.4 and < 0.7', () => {
      expect(formatRelevanceLabel(0.4)).toBe('medium');
      expect(formatRelevanceLabel(0.5)).toBe('medium');
      expect(formatRelevanceLabel(0.69)).toBe('medium');
    });

    it('test_low_score: returns low for < 0.4', () => {
      expect(formatRelevanceLabel(0.0)).toBe('low');
      expect(formatRelevanceLabel(0.2)).toBe('low');
      expect(formatRelevanceLabel(0.39)).toBe('low');
    });

    it('test_boundary_values: exact boundary values', () => {
      expect(formatRelevanceLabel(0.7)).toBe('high');
      expect(formatRelevanceLabel(0.4)).toBe('medium');
      expect(formatRelevanceLabel(0.399)).toBe('low');
    });
  });

  // ===========================================================================
  // VM Construction Tests
  // ===========================================================================

  describe('Construction', () => {
    it('test_default_threshold: defaults to 0.3', () => {
      const vm = new SpecSuggestionsVM();
      expect(vm.threshold).toBe(0.3);
    });

    it('test_custom_threshold: accepts custom threshold', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      expect(vm.threshold).toBe(0.5);
    });

    it('test_initial_state: starts idle with no results or overrides', () => {
      const vm = new SpecSuggestionsVM();
      expect(vm.status).toBe('idle');
      expect(vm.hasResults).toBe(false);
      expect(vm.resultCount).toBe(0);
      expect(vm.error).toBe('');
      expect(vm.items).toEqual([]);
      expect(vm.selectedFilePaths).toEqual([]);
      expect(vm.hasManualOverrides).toBe(false);
      expect(vm.manualOverrideCount).toBe(0);
      expect(vm.isPanelVisible).toBe(false);
    });
  });

  // ===========================================================================
  // setResults Tests
  // ===========================================================================

  describe('setResults', () => {
    it('test_items_sorted_by_score_desc: items are sorted by score descending', () => {
      const vm = new SpecSuggestionsVM();
      vm.setResults([
        makeResult('specs/low.md', 0.2),
        makeResult('specs/high.md', 0.9),
        makeResult('specs/mid.md', 0.5),
      ]);
      expect(vm.items.map(i => i.spec.path)).toEqual([
        'specs/high.md',
        'specs/mid.md',
        'specs/low.md',
      ]);
    });

    it('test_threshold_splits_correctly: above/below threshold flags', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([
        makeResult('specs/above.md', 0.8),
        makeResult('specs/at.md', 0.5),
        makeResult('specs/below.md', 0.3),
      ]);
      const items = vm.items;
      expect(items[0]!.isAboveThreshold).toBe(true); // 0.8
      expect(items[1]!.isAboveThreshold).toBe(true); // 0.5 (>= threshold)
      expect(items[2]!.isAboveThreshold).toBe(false); // 0.3
    });

    it('test_all_above_threshold: all items selected when all above', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.9), makeResult('specs/b.md', 0.5)]);
      expect(vm.selectedFilePaths).toEqual(['specs/a.md', 'specs/b.md']);
    });

    it('test_all_below_threshold: no items selected when all below', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.8 });
      vm.setResults([makeResult('specs/a.md', 0.5), makeResult('specs/b.md', 0.3)]);
      expect(vm.selectedFilePaths).toEqual([]);
    });

    it('test_mixed_results: correct split of selected/unselected', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([
        makeResult('specs/high.md', 0.8),
        makeResult('specs/low.md', 0.2),
        makeResult('specs/mid.md', 0.6),
      ]);
      expect(vm.selectedFilePaths).toEqual(['specs/high.md', 'specs/mid.md']);
    });

    it('test_empty_results: hasResults is false', () => {
      const vm = new SpecSuggestionsVM();
      vm.setResults([]);
      expect(vm.hasResults).toBe(false);
      expect(vm.resultCount).toBe(0);
      expect(vm.status).toBe('results');
    });
  });

  // ===========================================================================
  // cycleFileState Tests
  // ===========================================================================

  describe('cycleFileState', () => {
    it('test_cycle_above_threshold_auto_to_excluded: above-threshold auto -> force-excluded', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      expect(vm.items[0]!.selectionState).toBe('auto');
      expect(vm.items[0]!.isSelected).toBe(true);

      vm.cycleFileState('specs/a.md');
      expect(vm.items[0]!.selectionState).toBe('force-excluded');
      expect(vm.items[0]!.isSelected).toBe(false);
    });

    it('test_cycle_above_threshold_excluded_to_auto: force-excluded -> auto', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      vm.cycleFileState('specs/a.md'); // auto -> force-excluded
      vm.cycleFileState('specs/a.md'); // force-excluded -> auto
      expect(vm.items[0]!.selectionState).toBe('auto');
      expect(vm.items[0]!.isSelected).toBe(true);
    });

    it('test_cycle_below_threshold_auto_to_selected: below-threshold auto -> force-selected', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([makeResult('specs/a.md', 0.2)]);
      expect(vm.items[0]!.isSelected).toBe(false);

      vm.cycleFileState('specs/a.md');
      expect(vm.items[0]!.selectionState).toBe('force-selected');
      expect(vm.items[0]!.isSelected).toBe(true);
    });

    it('test_cycle_below_threshold_selected_to_excluded: force-selected -> force-excluded', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([makeResult('specs/a.md', 0.2)]);
      vm.cycleFileState('specs/a.md'); // auto -> force-selected
      vm.cycleFileState('specs/a.md'); // force-selected -> force-excluded
      expect(vm.items[0]!.selectionState).toBe('force-excluded');
      expect(vm.items[0]!.isSelected).toBe(false);
    });

    it('test_cycle_below_threshold_excluded_to_auto: force-excluded -> auto', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([makeResult('specs/a.md', 0.2)]);
      vm.cycleFileState('specs/a.md'); // auto -> force-selected
      vm.cycleFileState('specs/a.md'); // force-selected -> force-excluded
      vm.cycleFileState('specs/a.md'); // force-excluded -> auto
      expect(vm.items[0]!.selectionState).toBe('auto');
      expect(vm.items[0]!.isSelected).toBe(false);
    });

    it('test_cycle_full_below_threshold_loop: auto -> selected -> excluded -> auto', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([makeResult('specs/a.md', 0.2)]);

      const states: string[] = [];
      states.push(vm.items[0]!.selectionState);
      vm.cycleFileState('specs/a.md');
      states.push(vm.items[0]!.selectionState);
      vm.cycleFileState('specs/a.md');
      states.push(vm.items[0]!.selectionState);
      vm.cycleFileState('specs/a.md');
      states.push(vm.items[0]!.selectionState);

      expect(states).toEqual(['auto', 'force-selected', 'force-excluded', 'auto']);
    });

    it('test_cycle_preserves_other_items: cycling one item does not affect others', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8), makeResult('specs/b.md', 0.6)]);
      vm.cycleFileState('specs/a.md');
      expect(vm.items[0]!.selectionState).toBe('force-excluded'); // a.md (score 0.8)
      expect(vm.items[1]!.selectionState).toBe('auto'); // b.md unchanged
    });

    it('test_cycle_nonexistent_path: no-op for unknown path', () => {
      const vm = new SpecSuggestionsVM();
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      vm.cycleFileState('specs/nonexistent.md');
      expect(vm.items[0]!.selectionState).toBe('auto');
      expect(vm.manualOverrideCount).toBe(0);
    });
  });

  // ===========================================================================
  // Override Persistence Tests
  // ===========================================================================

  describe('Override persistence', () => {
    it('test_override_persists_same_files: override kept when setResults has same files', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      vm.cycleFileState('specs/a.md'); // auto -> force-excluded

      // Update results with same file
      vm.setResults([makeResult('specs/a.md', 0.9)]);
      expect(vm.items[0]!.selectionState).toBe('force-excluded');
      expect(vm.items[0]!.isManualOverride).toBe(true);
    });

    it('test_override_persists_different_files_same_path: override reapplied', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8), makeResult('specs/b.md', 0.6)]);
      vm.cycleFileState('specs/a.md'); // force-excluded

      // New results include the path with different score
      vm.setResults([makeResult('specs/a.md', 0.5), makeResult('specs/c.md', 0.7)]);
      const itemA = vm.items.find(i => i.spec.path === 'specs/a.md');
      expect(itemA!.selectionState).toBe('force-excluded');
      expect(itemA!.isManualOverride).toBe(true);
    });

    it('test_override_becomes_dormant: override not in items when path gone', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      vm.cycleFileState('specs/a.md'); // force-excluded

      // Results no longer include specs/a.md
      vm.setResults([makeResult('specs/b.md', 0.7)]);
      expect(vm.items).toHaveLength(1);
      expect(vm.items[0]!.spec.path).toBe('specs/b.md');
      expect(vm.hasManualOverrides).toBe(false);
    });

    it('test_dormant_override_reactivates: override reappears when path returns', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      vm.cycleFileState('specs/a.md'); // force-excluded

      // Remove the file
      vm.setResults([makeResult('specs/b.md', 0.7)]);
      expect(vm.items.find(i => i.spec.path === 'specs/a.md')).toBeUndefined();

      // Bring it back
      vm.setResults([makeResult('specs/a.md', 0.6), makeResult('specs/b.md', 0.7)]);
      const itemA = vm.items.find(i => i.spec.path === 'specs/a.md');
      expect(itemA!.selectionState).toBe('force-excluded');
      expect(itemA!.isSelected).toBe(false);
    });

    it('test_clear_overrides: clearOverrides removes all overrides', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.8), makeResult('specs/b.md', 0.6)]);
      vm.cycleFileState('specs/a.md');
      vm.cycleFileState('specs/b.md');
      expect(vm.hasManualOverrides).toBe(true);

      vm.clearOverrides();
      expect(vm.hasManualOverrides).toBe(false);
      expect(vm.items.every(i => i.selectionState === 'auto')).toBe(true);
    });
  });

  // ===========================================================================
  // selectedFilePaths Tests
  // ===========================================================================

  describe('selectedFilePaths', () => {
    it('test_returns_only_selected: filters to effectively selected paths', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([makeResult('specs/above.md', 0.8), makeResult('specs/below.md', 0.2)]);
      expect(vm.selectedFilePaths).toEqual(['specs/above.md']);
    });

    it('test_includes_force_selected_below: force-selected below threshold included', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.5 });
      vm.setResults([makeResult('specs/low.md', 0.2)]);
      vm.setFileState('specs/low.md', 'force-selected');
      expect(vm.selectedFilePaths).toEqual(['specs/low.md']);
    });

    it('test_excludes_force_excluded_above: force-excluded above threshold excluded', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/high.md', 0.9)]);
      vm.setFileState('specs/high.md', 'force-excluded');
      expect(vm.selectedFilePaths).toEqual([]);
    });

    it('test_empty_when_no_results: empty array when no results', () => {
      const vm = new SpecSuggestionsVM();
      expect(vm.selectedFilePaths).toEqual([]);
    });
  });

  // ===========================================================================
  // Status Transition Tests
  // ===========================================================================

  describe('Status transitions', () => {
    it('test_idle_to_searching_to_results: full success flow', () => {
      const vm = new SpecSuggestionsVM();
      expect(vm.status).toBe('idle');

      vm.setSearching();
      expect(vm.status).toBe('searching');

      vm.setResults([makeResult('specs/a.md', 0.8)]);
      expect(vm.status).toBe('results');
      expect(vm.hasResults).toBe(true);
    });

    it('test_idle_to_searching_to_error: full error flow', () => {
      const vm = new SpecSuggestionsVM();
      vm.setSearching();
      expect(vm.status).toBe('searching');

      vm.setError('Search failed');
      expect(vm.status).toBe('error');
      expect(vm.error).toBe('Search failed');
    });

    it('test_clear_resets_to_idle: clear resets status and all state', () => {
      const vm = new SpecSuggestionsVM();
      vm.setResults([makeResult('specs/a.md', 0.8)]);
      vm.cycleFileState('specs/a.md');

      vm.clear();
      expect(vm.status).toBe('idle');
      expect(vm.hasResults).toBe(false);
      expect(vm.hasManualOverrides).toBe(false);
      expect(vm.error).toBe('');
    });

    it('test_is_panel_visible: true for searching and results, false otherwise', () => {
      const vm = new SpecSuggestionsVM();
      expect(vm.isPanelVisible).toBe(false); // idle

      vm.setSearching();
      expect(vm.isPanelVisible).toBe(true); // searching

      vm.setResults([]);
      expect(vm.isPanelVisible).toBe(true); // results (even empty)

      vm.setError('err');
      expect(vm.isPanelVisible).toBe(false); // error

      vm.setIdle();
      expect(vm.isPanelVisible).toBe(false); // idle
    });
  });

  // ===========================================================================
  // Edge Case Tests
  // ===========================================================================

  describe('Edge cases', () => {
    it('test_single_result: works with one result', () => {
      const vm = new SpecSuggestionsVM();
      vm.setResults([makeResult('specs/only.md', 0.5)]);
      expect(vm.items).toHaveLength(1);
      expect(vm.resultCount).toBe(1);
      expect(vm.items[0]!.spec.path).toBe('specs/only.md');
    });

    it('test_score_at_threshold_boundary: score exactly at threshold is above', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/edge.md', 0.3)]);
      expect(vm.items[0]!.isAboveThreshold).toBe(true);
      expect(vm.items[0]!.isSelected).toBe(true);
    });

    it('test_set_threshold_changes_items: dynamic threshold update', () => {
      const vm = new SpecSuggestionsVM({ threshold: 0.3 });
      vm.setResults([makeResult('specs/a.md', 0.5), makeResult('specs/b.md', 0.2)]);
      expect(vm.selectedFilePaths).toEqual(['specs/a.md']);

      // Raise threshold so both are below
      vm.setThreshold(0.8);
      expect(vm.selectedFilePaths).toEqual([]);

      // Lower threshold so both are above
      vm.setThreshold(0.1);
      expect(vm.selectedFilePaths).toEqual(['specs/a.md', 'specs/b.md']);
    });
  });
});
