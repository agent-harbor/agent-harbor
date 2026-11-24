/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Diff Viewer ViewModel Tests
 *
 * Comprehensive test suite for diff viewer functionality covering:
 * - Initialization with various configurations
 * - File expansion and collapse operations
 * - Navigation between files
 * - Context lines configuration
 * - Scroll position tracking per file
 * - Computed properties (hasFiles, fileCount, totalLinesAdded, etc.)
 * - Diff content parsing (hunk headers, additions, deletions, context)
 * - Virtual scroll state management
 * - Edge cases (empty files, single file, file updates)
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect } from 'vitest';
import {
  DiffViewerVM,
  type DiffViewerConfig,
  type DiffFile,
  computeIntralineDiff,
  formatHunkHeader,
} from '@agent-harbor/webui-shared/viewmodel/diff-viewer-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Helper to create a test DiffFile fixture.
 */
function createDiffFile(overrides?: Partial<DiffFile>): DiffFile {
  return {
    id: 'file-1',
    path: 'src/main.ts',
    linesAdded: 10,
    linesRemoved: 5,
    status: 'modified',
    diffContent: '@@ -1,5 +1,10 @@\n context line\n+added line\n-removed line',
    ...overrides,
  };
}

/**
 * Helper to create a test configuration with multiple files.
 */
function createTestConfig(overrides?: Partial<DiffViewerConfig>): DiffViewerConfig {
  return {
    files: [
      createDiffFile({ id: 'file-1', path: 'src/main.ts', linesAdded: 10, linesRemoved: 5 }),
      createDiffFile({ id: 'file-2', path: 'src/utils.ts', linesAdded: 3, linesRemoved: 2 }),
      createDiffFile({ id: 'file-3', path: 'src/helpers.ts', linesAdded: 7, linesRemoved: 1 }),
    ],
    ...overrides,
  };
}

/**
 * Sample unified diff content for testing parsing.
 */
const SAMPLE_DIFF_CONTENT = `@@ -1,5 +1,7 @@
 context line 1
-removed line
+added line 1
+added line 2
 context line 2
 context line 3
@@ -10,3 +12,4 @@
 more context
-another removed
+another added`;

// =============================================================================
// Tests
// =============================================================================

describe('Diff Viewer ViewModel Tests', () => {
  // ---------------------------------------------------------------------------
  // Initialization Tests
  // ---------------------------------------------------------------------------
  describe('Initialization', () => {
    it('test_diff_viewer_empty_files: initial state with no files', () => {
      // Arrange & Act
      const vm = new DiffViewerVM({ files: [] });

      // Assert
      expect(vm.files).toEqual([]);
      expect(vm.hasFiles).toBe(false);
      expect(vm.fileCount).toBe(0);
      expect(vm.currentFile).toBeNull();
      expect(vm.currentFileIndex).toBe(0);
    });

    it('test_diff_viewer_with_files: initial state with files', () => {
      // Arrange & Act
      const config = createTestConfig();
      const vm = new DiffViewerVM(config);

      // Assert
      expect(vm.files).toHaveLength(3);
      expect(vm.hasFiles).toBe(true);
      expect(vm.fileCount).toBe(3);
      expect(vm.currentFile).not.toBeNull();
      expect(vm.currentFile?.id).toBe('file-1');
    });

    it('test_diff_viewer_default_context_lines: default context is 3', () => {
      // Arrange & Act
      const vm = new DiffViewerVM({ files: [] });

      // Assert
      expect(vm.contextLines).toBe(3);
    });

    it('test_diff_viewer_custom_context_lines: custom context lines in config', () => {
      // Arrange & Act
      const vm = new DiffViewerVM({ files: [], contextLines: 5 });

      // Assert
      expect(vm.contextLines).toBe(5);
    });
  });

  // ---------------------------------------------------------------------------
  // File Expansion Tests
  // ---------------------------------------------------------------------------
  describe('File Expansion', () => {
    it('test_diff_viewer_all_collapsed_initially: all files collapsed by default', () => {
      // Arrange & Act
      const vm = new DiffViewerVM(createTestConfig());

      // Assert
      expect(vm.expandedFiles.size).toBe(0);
      expect(vm.isFileExpanded('file-1')).toBe(false);
      expect(vm.isFileExpanded('file-2')).toBe(false);
      expect(vm.isFileExpanded('file-3')).toBe(false);
    });

    it('test_diff_viewer_expand_file: expandFile adds to expandedFiles', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act
      vm.expandFile('file-1');

      // Assert
      expect(vm.isFileExpanded('file-1')).toBe(true);
      expect(vm.expandedFiles.has('file-1')).toBe(true);
    });

    it('test_diff_viewer_collapse_file: collapseFile removes from expandedFiles', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.expandFile('file-1');
      expect(vm.isFileExpanded('file-1')).toBe(true);

      // Act
      vm.collapseFile('file-1');

      // Assert
      expect(vm.isFileExpanded('file-1')).toBe(false);
      expect(vm.expandedFiles.has('file-1')).toBe(false);
    });

    it('test_diff_viewer_toggle_expand: toggleFileExpanded toggles state', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      expect(vm.isFileExpanded('file-1')).toBe(false);

      // Act: Toggle on
      vm.toggleFileExpanded('file-1');

      // Assert
      expect(vm.isFileExpanded('file-1')).toBe(true);

      // Act: Toggle off
      vm.toggleFileExpanded('file-1');

      // Assert
      expect(vm.isFileExpanded('file-1')).toBe(false);
    });

    it('test_diff_viewer_expand_all: expandAll expands all files', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act
      vm.expandAll();

      // Assert
      expect(vm.expandedFiles.size).toBe(3);
      expect(vm.isFileExpanded('file-1')).toBe(true);
      expect(vm.isFileExpanded('file-2')).toBe(true);
      expect(vm.isFileExpanded('file-3')).toBe(true);
    });

    it('test_diff_viewer_collapse_all: collapseAll collapses all files', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.expandAll();
      expect(vm.expandedFiles.size).toBe(3);

      // Act
      vm.collapseAll();

      // Assert
      expect(vm.expandedFiles.size).toBe(0);
      expect(vm.isFileExpanded('file-1')).toBe(false);
      expect(vm.isFileExpanded('file-2')).toBe(false);
      expect(vm.isFileExpanded('file-3')).toBe(false);
    });

    it('test_diff_viewer_is_file_expanded: isFileExpanded returns correct state', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act
      vm.expandFile('file-2');

      // Assert
      expect(vm.isFileExpanded('file-1')).toBe(false);
      expect(vm.isFileExpanded('file-2')).toBe(true);
      expect(vm.isFileExpanded('file-3')).toBe(false);
    });

    it('test_diff_viewer_expand_nonexistent: expanding non-existent file ID is safe', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act: Should not throw
      vm.expandFile('nonexistent-file');

      // Assert: The ID is added (no validation against file list)
      expect(vm.isFileExpanded('nonexistent-file')).toBe(true);
    });
  });

  // ---------------------------------------------------------------------------
  // Navigation Tests
  // ---------------------------------------------------------------------------
  describe('Navigation', () => {
    it('test_diff_viewer_initial_file_index: currentFileIndex starts at 0', () => {
      // Arrange & Act
      const vm = new DiffViewerVM(createTestConfig());

      // Assert
      expect(vm.currentFileIndex).toBe(0);
    });

    it('test_diff_viewer_navigate_to_file: navigateToFile sets currentFileIndex', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act
      vm.navigateToFile(2);

      // Assert
      expect(vm.currentFileIndex).toBe(2);
      expect(vm.currentFile?.id).toBe('file-3');
    });

    it('test_diff_viewer_navigate_next: navigateByDirection next increments index', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      expect(vm.currentFileIndex).toBe(0);

      // Act
      vm.navigateByDirection('next');

      // Assert
      expect(vm.currentFileIndex).toBe(1);
      expect(vm.currentFile?.id).toBe('file-2');
    });

    it('test_diff_viewer_navigate_prev: navigateByDirection prev decrements index', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.navigateToFile(2);
      expect(vm.currentFileIndex).toBe(2);

      // Act
      vm.navigateByDirection('prev');

      // Assert
      expect(vm.currentFileIndex).toBe(1);
      expect(vm.currentFile?.id).toBe('file-2');
    });

    it('test_diff_viewer_navigate_first: navigateByDirection first goes to 0', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.navigateToFile(2);
      expect(vm.currentFileIndex).toBe(2);

      // Act
      vm.navigateByDirection('first');

      // Assert
      expect(vm.currentFileIndex).toBe(0);
      expect(vm.currentFile?.id).toBe('file-1');
    });

    it('test_diff_viewer_navigate_last: navigateByDirection last goes to last', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      expect(vm.currentFileIndex).toBe(0);

      // Act
      vm.navigateByDirection('last');

      // Assert
      expect(vm.currentFileIndex).toBe(2);
      expect(vm.currentFile?.id).toBe('file-3');
    });

    it('test_diff_viewer_can_navigate_prev: canNavigatePrev is false at index 0', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Assert
      expect(vm.currentFileIndex).toBe(0);
      expect(vm.canNavigatePrev).toBe(false);

      // Act: Move to index 1
      vm.navigateToFile(1);

      // Assert
      expect(vm.canNavigatePrev).toBe(true);
    });

    it('test_diff_viewer_can_navigate_next: canNavigateNext is false at last file', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Assert: At index 0, can navigate next
      expect(vm.canNavigateNext).toBe(true);

      // Act: Move to last file
      vm.navigateToFile(2);

      // Assert
      expect(vm.currentFileIndex).toBe(2);
      expect(vm.canNavigateNext).toBe(false);
    });

    it('test_diff_viewer_navigate_bounds: navigation respects bounds (no wrap)', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act: Try to navigate prev at index 0
      vm.navigateByDirection('prev');

      // Assert: Should stay at 0
      expect(vm.currentFileIndex).toBe(0);

      // Act: Navigate to last and try to go next
      vm.navigateToFile(2);
      vm.navigateByDirection('next');

      // Assert: Should stay at last
      expect(vm.currentFileIndex).toBe(2);
    });

    it('test_diff_viewer_current_file: currentFile returns correct file', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Assert initial
      expect(vm.currentFile?.id).toBe('file-1');
      expect(vm.currentFile?.path).toBe('src/main.ts');

      // Act: Navigate
      vm.navigateToFile(1);

      // Assert
      expect(vm.currentFile?.id).toBe('file-2');
      expect(vm.currentFile?.path).toBe('src/utils.ts');
    });
  });

  // ---------------------------------------------------------------------------
  // Context Lines Tests
  // ---------------------------------------------------------------------------
  describe('Context Lines', () => {
    it('test_diff_viewer_set_context_lines: setContextLines updates value', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      expect(vm.contextLines).toBe(3);

      // Act
      vm.setContextLines(5);

      // Assert
      expect(vm.contextLines).toBe(5);
    });

    it('test_diff_viewer_context_min_zero: context lines minimum is 0', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [], contextLines: -5 });

      // Assert
      expect(vm.contextLines).toBe(0);

      // Act: Try to set negative via method
      vm.setContextLines(-10);

      // Assert
      expect(vm.contextLines).toBe(0);
    });

    it('test_diff_viewer_context_max_ten: context lines maximum is 10', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [], contextLines: 15 });

      // Assert
      expect(vm.contextLines).toBe(10);

      // Act: Try to set higher via method
      vm.setContextLines(100);

      // Assert
      expect(vm.contextLines).toBe(10);
    });

    it('test_diff_viewer_context_clamps: out of range values are clamped', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Act & Assert: Below minimum
      vm.setContextLines(-1);
      expect(vm.contextLines).toBe(0);

      // Act & Assert: Above maximum
      vm.setContextLines(11);
      expect(vm.contextLines).toBe(10);

      // Act & Assert: At boundaries
      vm.setContextLines(0);
      expect(vm.contextLines).toBe(0);

      vm.setContextLines(10);
      expect(vm.contextLines).toBe(10);

      // Act & Assert: Normal value
      vm.setContextLines(5);
      expect(vm.contextLines).toBe(5);
    });
  });

  // ---------------------------------------------------------------------------
  // Scroll Position Tests
  // ---------------------------------------------------------------------------
  describe('Scroll Position', () => {
    it('test_diff_viewer_scroll_default_zero: default scroll position is 0', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Assert
      expect(vm.getScrollPosition('file-1')).toBe(0);
      expect(vm.getScrollPosition('nonexistent')).toBe(0);
    });

    it('test_diff_viewer_set_scroll_position: setScrollPosition saves position', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act
      vm.setScrollPosition('file-1', 42);

      // Assert
      expect(vm.getScrollPosition('file-1')).toBe(42);
    });

    it('test_diff_viewer_get_scroll_position: getScrollPosition retrieves position', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.setScrollPosition('file-2', 100);

      // Act & Assert
      expect(vm.getScrollPosition('file-2')).toBe(100);
      expect(vm.getScrollPosition('file-1')).toBe(0); // Not set
    });

    it('test_diff_viewer_scroll_per_file: each file has independent scroll', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act
      vm.setScrollPosition('file-1', 10);
      vm.setScrollPosition('file-2', 20);
      vm.setScrollPosition('file-3', 30);

      // Assert
      expect(vm.getScrollPosition('file-1')).toBe(10);
      expect(vm.getScrollPosition('file-2')).toBe(20);
      expect(vm.getScrollPosition('file-3')).toBe(30);

      // Act: Update one
      vm.setScrollPosition('file-2', 200);

      // Assert: Others unchanged
      expect(vm.getScrollPosition('file-1')).toBe(10);
      expect(vm.getScrollPosition('file-2')).toBe(200);
      expect(vm.getScrollPosition('file-3')).toBe(30);
    });
  });

  // ---------------------------------------------------------------------------
  // Computed Properties Tests
  // ---------------------------------------------------------------------------
  describe('Computed Properties', () => {
    it('test_diff_viewer_has_files: hasFiles computed correctly', () => {
      // Arrange & Assert: No files
      const vmEmpty = new DiffViewerVM({ files: [] });
      expect(vmEmpty.hasFiles).toBe(false);

      // Arrange & Assert: With files
      const vmWithFiles = new DiffViewerVM(createTestConfig());
      expect(vmWithFiles.hasFiles).toBe(true);
    });

    it('test_diff_viewer_file_count: fileCount computed correctly', () => {
      // Arrange & Assert: No files
      const vmEmpty = new DiffViewerVM({ files: [] });
      expect(vmEmpty.fileCount).toBe(0);

      // Arrange & Assert: With files
      const vmWithFiles = new DiffViewerVM(createTestConfig());
      expect(vmWithFiles.fileCount).toBe(3);
    });

    it('test_diff_viewer_total_lines_added: totalLinesAdded sums all files', () => {
      // Arrange: Files with 10, 3, 7 lines added = 20 total
      const vm = new DiffViewerVM(createTestConfig());

      // Assert
      expect(vm.totalLinesAdded).toBe(20);
    });

    it('test_diff_viewer_total_lines_removed: totalLinesRemoved sums all files', () => {
      // Arrange: Files with 5, 2, 1 lines removed = 8 total
      const vm = new DiffViewerVM(createTestConfig());

      // Assert
      expect(vm.totalLinesRemoved).toBe(8);
    });
  });

  // ---------------------------------------------------------------------------
  // Diff Parsing Tests
  // ---------------------------------------------------------------------------
  describe('Diff Parsing', () => {
    it('test_diff_viewer_parse_empty: parseDiffLines handles empty string', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Act & Assert
      expect(vm.parseDiffLines('')).toEqual([]);
      expect(vm.parseDiffLines('   ')).toEqual([]);
    });

    it('test_diff_viewer_parse_hunk: parseDiffLines identifies hunk headers', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      const diffContent = '@@ -1,5 +1,10 @@ function foo()';

      // Act
      const lines = vm.parseDiffLines(diffContent);

      // Assert
      expect(lines).toHaveLength(1);
      expect(lines[0]!.type).toBe('hunk');
      expect(lines[0]!.content).toBe('@@ -1,5 +1,10 @@ function foo()');
      expect(lines[0]!.oldLineNumber).toBeNull();
      expect(lines[0]!.newLineNumber).toBeNull();
    });

    it('test_diff_viewer_parse_additions: parseDiffLines identifies additions', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      const diffContent = '@@ -1,1 +1,2 @@\n+added line';

      // Act
      const lines = vm.parseDiffLines(diffContent);

      // Assert
      expect(lines).toHaveLength(2);
      expect(lines[1]!.type).toBe('addition');
      expect(lines[1]!.content).toBe('added line');
      expect(lines[1]!.oldLineNumber).toBeNull();
      expect(lines[1]!.newLineNumber).toBe(1);
    });

    it('test_diff_viewer_parse_deletions: parseDiffLines identifies deletions', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      const diffContent = '@@ -1,2 +1,1 @@\n-removed line';

      // Act
      const lines = vm.parseDiffLines(diffContent);

      // Assert
      expect(lines).toHaveLength(2);
      expect(lines[1]!.type).toBe('deletion');
      expect(lines[1]!.content).toBe('removed line');
      expect(lines[1]!.oldLineNumber).toBe(1);
      expect(lines[1]!.newLineNumber).toBeNull();
    });

    it('test_diff_viewer_parse_context: parseDiffLines identifies context lines', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      const diffContent = '@@ -1,2 +1,2 @@\n context line';

      // Act
      const lines = vm.parseDiffLines(diffContent);

      // Assert
      expect(lines).toHaveLength(2);
      expect(lines[1]!.type).toBe('context');
      expect(lines[1]!.content).toBe('context line');
      expect(lines[1]!.oldLineNumber).toBe(1);
      expect(lines[1]!.newLineNumber).toBe(1);
    });

    it('test_diff_viewer_parse_line_numbers: line numbers calculated correctly', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Act
      const lines = vm.parseDiffLines(SAMPLE_DIFF_CONTENT);

      // Assert: Check specific line numbers
      // After @@ -1,5 +1,7 @@, we have:
      // - context line 1: old=1, new=1
      // - removed line: old=2, new=null
      // - added line 1: old=null, new=2
      // - added line 2: old=null, new=3
      // - context line 2: old=3, new=4
      // - context line 3: old=4, new=5

      // Find the first context line after first hunk
      const firstContext = lines[1]!;
      expect(firstContext.type).toBe('context');
      expect(firstContext.oldLineNumber).toBe(1);
      expect(firstContext.newLineNumber).toBe(1);

      // Find the deletion
      const deletion = lines.find(l => l.type === 'deletion' && l.content === 'removed line');
      expect(deletion).toBeDefined();
      expect(deletion?.oldLineNumber).toBe(2);
      expect(deletion?.newLineNumber).toBeNull();

      // Find first addition
      const firstAddition = lines.find(l => l.type === 'addition' && l.content === 'added line 1');
      expect(firstAddition).toBeDefined();
      expect(firstAddition?.oldLineNumber).toBeNull();
      expect(firstAddition?.newLineNumber).toBe(2);
    });
  });

  // ---------------------------------------------------------------------------
  // Virtual Scroll Tests
  // ---------------------------------------------------------------------------
  describe('Virtual Scroll', () => {
    it('test_diff_viewer_virtual_scroll_initial: initial virtual scroll state', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Assert
      const state = vm.virtualScrollState;
      expect(state.startIndex).toBe(0);
      expect(state.endIndex).toBe(0);
      expect(state.totalLines).toBe(0);
      expect(state.visibleLines).toBe(0);
      expect(state.scrollOffset).toBe(0);
    });

    it('test_diff_viewer_set_virtual_scroll: setVirtualScrollState updates state', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Act
      vm.setVirtualScrollState({
        startIndex: 10,
        endIndex: 50,
        totalLines: 100,
        visibleLines: 40,
        scrollOffset: 200,
      });

      // Assert
      const state = vm.virtualScrollState;
      expect(state.startIndex).toBe(10);
      expect(state.endIndex).toBe(50);
      expect(state.totalLines).toBe(100);
      expect(state.visibleLines).toBe(40);
      expect(state.scrollOffset).toBe(200);
    });

    it('test_diff_viewer_virtual_scroll_partial: partial updates merge correctly', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      vm.setVirtualScrollState({
        startIndex: 0,
        endIndex: 20,
        totalLines: 100,
        visibleLines: 20,
        scrollOffset: 0,
      });

      // Act: Partial update
      vm.setVirtualScrollState({
        startIndex: 10,
        scrollOffset: 150,
      });

      // Assert: Merged state
      const state = vm.virtualScrollState;
      expect(state.startIndex).toBe(10);
      expect(state.endIndex).toBe(20); // Unchanged
      expect(state.totalLines).toBe(100); // Unchanged
      expect(state.visibleLines).toBe(20); // Unchanged
      expect(state.scrollOffset).toBe(150);
    });
  });

  // ---------------------------------------------------------------------------
  // Edge Cases
  // ---------------------------------------------------------------------------
  describe('Edge Cases', () => {
    it('test_diff_viewer_single_file: single file navigation', () => {
      // Arrange
      const vm = new DiffViewerVM({
        files: [createDiffFile({ id: 'only-file' })],
      });

      // Assert
      expect(vm.fileCount).toBe(1);
      expect(vm.currentFileIndex).toBe(0);
      expect(vm.canNavigatePrev).toBe(false);
      expect(vm.canNavigateNext).toBe(false);
      expect(vm.currentFile?.id).toBe('only-file');

      // Act: Try to navigate (should be no-op)
      vm.navigateByDirection('next');
      expect(vm.currentFileIndex).toBe(0);

      vm.navigateByDirection('prev');
      expect(vm.currentFileIndex).toBe(0);
    });

    it('test_diff_viewer_update_files: updateFiles replaces file list', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      expect(vm.fileCount).toBe(3);

      // Act
      const newFiles = [
        createDiffFile({ id: 'new-file-1', path: 'new/path1.ts' }),
        createDiffFile({ id: 'new-file-2', path: 'new/path2.ts' }),
      ];
      vm.updateFiles(newFiles);

      // Assert
      expect(vm.fileCount).toBe(2);
      expect(vm.files[0]!.id).toBe('new-file-1');
      expect(vm.files[1]!.id).toBe('new-file-2');
    });

    it('test_diff_viewer_update_resets_index: updating files resets currentFileIndex', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.navigateToFile(2);
      expect(vm.currentFileIndex).toBe(2);

      // Act
      vm.updateFiles([createDiffFile({ id: 'new-file' })]);

      // Assert
      expect(vm.currentFileIndex).toBe(0);
    });

    it('test_diff_viewer_update_clears_stale_expansion: updateFiles clears expansion for removed files', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.expandFile('file-1');
      vm.expandFile('file-2');
      expect(vm.isFileExpanded('file-1')).toBe(true);
      expect(vm.isFileExpanded('file-2')).toBe(true);

      // Act: Update with only file-1
      vm.updateFiles([createDiffFile({ id: 'file-1' })]);

      // Assert: file-2 expansion cleared, file-1 retained
      expect(vm.isFileExpanded('file-1')).toBe(true);
      expect(vm.isFileExpanded('file-2')).toBe(false);
    });

    it('test_diff_viewer_update_clears_stale_scroll: updateFiles clears scroll positions for removed files', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.setScrollPosition('file-1', 10);
      vm.setScrollPosition('file-2', 20);
      expect(vm.getScrollPosition('file-1')).toBe(10);
      expect(vm.getScrollPosition('file-2')).toBe(20);

      // Act: Update with only file-1
      vm.updateFiles([createDiffFile({ id: 'file-1' })]);

      // Assert: file-2 scroll cleared, file-1 retained
      expect(vm.getScrollPosition('file-1')).toBe(10);
      expect(vm.getScrollPosition('file-2')).toBe(0);
    });

    it('test_diff_viewer_navigate_empty: navigation with empty files is safe', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Act: Should not throw
      vm.navigateByDirection('next');
      vm.navigateByDirection('prev');
      vm.navigateByDirection('first');
      vm.navigateByDirection('last');
      vm.navigateToFile(5);

      // Assert
      expect(vm.currentFileIndex).toBe(0);
      expect(vm.currentFile).toBeNull();
    });

    it('test_diff_viewer_navigate_to_file_clamps: navigateToFile clamps out of range indices', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());

      // Act: Negative index
      vm.navigateToFile(-5);
      expect(vm.currentFileIndex).toBe(0);

      // Act: Index beyond length
      vm.navigateToFile(100);
      expect(vm.currentFileIndex).toBe(2);
    });

    it('test_diff_viewer_file_statuses: handles all file status types', () => {
      // Arrange
      const vm = new DiffViewerVM({
        files: [
          createDiffFile({ id: 'f1', status: 'added' }),
          createDiffFile({ id: 'f2', status: 'modified' }),
          createDiffFile({ id: 'f3', status: 'deleted' }),
          createDiffFile({ id: 'f4', status: 'renamed', oldPath: 'old/path.ts' }),
        ],
      });

      // Assert
      expect(vm.files[0]!.status).toBe('added');
      expect(vm.files[1]!.status).toBe('modified');
      expect(vm.files[2]!.status).toBe('deleted');
      expect(vm.files[3]!.status).toBe('renamed');
      expect(vm.files[3]!.oldPath).toBe('old/path.ts');
    });

    it('test_diff_viewer_parse_multiline_hunk: parses multiple hunk headers', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Act
      const lines = vm.parseDiffLines(SAMPLE_DIFF_CONTENT);

      // Assert: Should have 2 hunk headers
      const hunkLines = lines.filter(l => l.type === 'hunk');
      expect(hunkLines).toHaveLength(2);
      expect(hunkLines[0]!.content).toContain('@@ -1,5 +1,7 @@');
      expect(hunkLines[1]!.content).toContain('@@ -10,3 +12,4 @@');
    });

    it('test_diff_viewer_parse_hunk_without_count: parses hunk header without count', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      // Hunk header where count is omitted (implicitly 1)
      const diffContent = '@@ -5 +7 @@\n context';

      // Act
      const lines = vm.parseDiffLines(diffContent);

      // Assert
      expect(lines).toHaveLength(2);
      expect(lines[0]!.type).toBe('hunk');
      expect(lines[1]!.type).toBe('context');
      expect(lines[1]!.oldLineNumber).toBe(5);
      expect(lines[1]!.newLineNumber).toBe(7);
    });

    it('test_diff_viewer_totals_empty: totals are 0 with no files', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Assert
      expect(vm.totalLinesAdded).toBe(0);
      expect(vm.totalLinesRemoved).toBe(0);
    });

    it('test_diff_viewer_scroll_positions_map: scrollPositions returns the map', () => {
      // Arrange
      const vm = new DiffViewerVM(createTestConfig());
      vm.setScrollPosition('file-1', 10);
      vm.setScrollPosition('file-2', 20);

      // Act
      const positions = vm.scrollPositions;

      // Assert
      expect(positions.size).toBe(2);
      expect(positions.get('file-1')).toBe(10);
      expect(positions.get('file-2')).toBe(20);
    });

    it('test_diff_viewer_context_lines_float: float values are floored', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [], contextLines: 5.7 });

      // Assert
      expect(vm.contextLines).toBe(5);

      // Act
      vm.setContextLines(7.9);

      // Assert
      expect(vm.contextLines).toBe(7);
    });
  });

  // ---------------------------------------------------------------------------
  // M4 Verification Tests: Diff Visualization
  // ---------------------------------------------------------------------------
  describe('M4 Verification Tests', () => {
    /**
     * M4 Verification: test_diff_hunk_header_format
     *
     * Verifies that diff shows "@@ -15,7 +15,10 @@" header format.
     * The hunk header must follow the unified diff format specification.
     *
     * Reference: https://www.gnu.org/software/diffutils/manual/html_node/Detailed-Unified.html
     */
    it('test_diff_hunk_header_format: verifies diff shows proper hunk header format', () => {
      // Arrange: Create old and new text that will generate a diff starting at line 15
      const vm = new DiffViewerVM({ files: [] });

      // Create text with 14 unchanged lines, then changes
      const contextLines = Array.from({ length: 14 }, (_, i) => `line ${i + 1}`);
      const oldText = [...contextLines, 'old line 15', 'old line 16', 'old line 17'].join('\n');
      const newText = [
        ...contextLines,
        'new line 15',
        'new line 16',
        'new line 17',
        'added line 18',
      ].join('\n');

      // Act
      const lines = vm.computeDiffFromText({ oldText, newText });

      // Assert: Find hunk header
      const hunkLines = lines.filter(l => l.type === 'hunk');
      expect(hunkLines.length).toBeGreaterThan(0);

      // Verify header format matches "@@ -X,Y +X,Z @@" pattern
      const hunkHeader = hunkLines[0]!.content;
      expect(hunkHeader).toMatch(/^@@ -\d+,\d+ \+\d+,\d+ @@$/);

      // Verify it captures the changes around line 15
      // The exact numbers depend on context size, but format must be correct
      const headerMatch = hunkHeader.match(/@@ -(\d+),(\d+) \+(\d+),(\d+) @@/);
      expect(headerMatch).not.toBeNull();

      // Verify header components are valid numbers
      const [, oldStart, oldCount, newStart, newCount] = headerMatch!;
      expect(parseInt(oldStart!, 10)).toBeGreaterThan(0);
      expect(parseInt(oldCount!, 10)).toBeGreaterThan(0);
      expect(parseInt(newStart!, 10)).toBeGreaterThan(0);
      expect(parseInt(newCount!, 10)).toBeGreaterThan(0);
    });

    /**
     * M4 Verification: test_diff_line_background_colors
     *
     * Verifies that added lines have green background and removed lines have red background.
     * This test validates the line type assignment which determines the background color.
     *
     * Design spec colors:
     * - added: --diff-add-bg (a tint of the success status)
     * - removed: --diff-del-bg (a tint of the error status)
     */
    it('test_diff_line_background_colors: verifies added lines are green, removed are red', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });
      const oldText = 'line 1\nremoved line\nline 3';
      const newText = 'line 1\nadded line\nline 3';

      // Act
      const lines = vm.computeDiffFromText({ oldText, newText });

      // Assert: Filter by line types
      const deletionLines = lines.filter(l => l.type === 'deletion');
      const additionLines = lines.filter(l => l.type === 'addition');
      const contextLines = lines.filter(l => l.type === 'context');
      const hunkLines = lines.filter(l => l.type === 'hunk');

      // Must have at least one of each relevant type
      expect(deletionLines.length).toBeGreaterThan(0);
      expect(additionLines.length).toBeGreaterThan(0);
      expect(contextLines.length).toBeGreaterThan(0);
      expect(hunkLines.length).toBeGreaterThan(0);

      // Verify deletion line contains expected content
      const deletionLine = deletionLines.find(l => l.content.includes('removed'));
      expect(deletionLine).toBeDefined();
      expect(deletionLine!.type).toBe('deletion');

      // Verify addition line contains expected content
      const additionLine = additionLines.find(l => l.content.includes('added'));
      expect(additionLine).toBeDefined();
      expect(additionLine!.type).toBe('addition');

      // Verify context lines are correctly typed
      for (const line of contextLines) {
        expect(line.type).toBe('context');
      }

      // The line types directly map to CSS classes in the component:
      // - 'deletion' -> --diff-del-bg
      // - 'addition' -> --diff-add-bg
      // - 'context' -> neutral background
    });

    /**
     * M4 Verification: test_diff_intraline_highlight_ranges
     *
     * Verifies that changed characters have brighter background highlighting.
     * When lines are modified (not purely added/removed), the specific characters
     * that changed should have highlight ranges for visual emphasis.
     *
     * Design spec colors:
     * - added highlight: --diff-add-hl (a stronger success tint)
     * - removed highlight: --diff-del-hl (a stronger error tint)
     */
    it('test_diff_intraline_highlight_ranges: verifies changed characters are highlighted', () => {
      // Arrange
      const vm = new DiffViewerVM({ files: [] });

      // Create a change where only part of the line is modified
      const oldText = 'function calculateTotal(items) {\n  return items.sum();\n}';
      const newText = 'function calculateSum(items) {\n  return items.sum();\n}';

      // Act
      const lines = vm.computeDiffFromText({ oldText, newText });

      // Assert: Find the deletion and addition lines with highlight ranges
      const deletionWithHighlight = lines.find(
        l => l.type === 'deletion' && l.highlightRanges && l.highlightRanges.length > 0,
      );
      const additionWithHighlight = lines.find(
        l => l.type === 'addition' && l.highlightRanges && l.highlightRanges.length > 0,
      );

      // Both the old and new versions of the changed line should have highlights
      expect(deletionWithHighlight).toBeDefined();
      expect(additionWithHighlight).toBeDefined();

      // Verify highlight ranges have valid structure
      expect(deletionWithHighlight!.highlightRanges!.length).toBeGreaterThan(0);
      expect(additionWithHighlight!.highlightRanges!.length).toBeGreaterThan(0);

      // Verify each range has start < end
      for (const range of deletionWithHighlight!.highlightRanges!) {
        expect(range.start).toBeLessThan(range.end);
        expect(range.start).toBeGreaterThanOrEqual(0);
        expect(range.end).toBeLessThanOrEqual(deletionWithHighlight!.content.length);
      }

      for (const range of additionWithHighlight!.highlightRanges!) {
        expect(range.start).toBeLessThan(range.end);
        expect(range.start).toBeGreaterThanOrEqual(0);
        expect(range.end).toBeLessThanOrEqual(additionWithHighlight!.content.length);
      }

      // Verify the highlight covers the changed portion ("Total" -> "Sum")
      // The change is at position 18-23 (calculateTotal vs calculateSum)
      const deletionRange = deletionWithHighlight!.highlightRanges![0]!;
      const additionRange = additionWithHighlight!.highlightRanges![0]!;

      // The highlighted portion should be around the changed word
      expect(deletionWithHighlight!.content.slice(deletionRange.start, deletionRange.end)).toBe(
        'Total',
      );
      expect(additionWithHighlight!.content.slice(additionRange.start, additionRange.end)).toBe(
        'Sum',
      );
    });

    /**
     * Additional M4 test: computeIntralineDiff function
     *
     * Tests the pure utility function for computing character-level differences.
     */
    it('test_intraline_diff_computation: verifies character-level diff algorithm', () => {
      // Use the imported computeIntralineDiff function

      // Test case 1: Simple word change
      const [oldRanges1, newRanges1] = computeIntralineDiff('Hello World', 'Hello Universe');
      expect(oldRanges1).toHaveLength(1);
      expect(newRanges1).toHaveLength(1);
      expect(oldRanges1[0]).toEqual({ start: 6, end: 11 }); // "World"
      expect(newRanges1[0]).toEqual({ start: 6, end: 14 }); // "Universe"

      // Test case 2: Identical strings
      const [oldRanges2, newRanges2] = computeIntralineDiff('same', 'same');
      expect(oldRanges2).toHaveLength(0);
      expect(newRanges2).toHaveLength(0);

      // Test case 3: Completely different strings
      const [oldRanges3, newRanges3] = computeIntralineDiff('abc', 'xyz');
      expect(oldRanges3).toHaveLength(1);
      expect(newRanges3).toHaveLength(1);
      expect(oldRanges3[0]).toEqual({ start: 0, end: 3 });
      expect(newRanges3[0]).toEqual({ start: 0, end: 3 });

      // Test case 4: Prefix match
      const [oldRanges4, newRanges4] = computeIntralineDiff('prefix_old', 'prefix_new');
      expect(oldRanges4).toHaveLength(1);
      expect(newRanges4).toHaveLength(1);
      expect(oldRanges4[0]).toEqual({ start: 7, end: 10 }); // "old"
      expect(newRanges4[0]).toEqual({ start: 7, end: 10 }); // "new"

      // Test case 5: Suffix match
      const [oldRanges5, newRanges5] = computeIntralineDiff('old_suffix', 'new_suffix');
      expect(oldRanges5).toHaveLength(1);
      expect(newRanges5).toHaveLength(1);
      expect(oldRanges5[0]).toEqual({ start: 0, end: 3 }); // "old"
      expect(newRanges5[0]).toEqual({ start: 0, end: 3 }); // "new"
    });

    /**
     * Additional M4 test: formatHunkHeader function
     *
     * Tests the hunk header formatting utility.
     */
    it('test_hunk_header_formatting: verifies hunk header format function', () => {
      // Use the imported formatHunkHeader function

      // Standard format
      expect(formatHunkHeader(1, 5, 1, 10)).toBe('@@ -1,5 +1,10 @@');
      expect(formatHunkHeader(15, 7, 15, 10)).toBe('@@ -15,7 +15,10 @@');
      expect(formatHunkHeader(100, 20, 105, 25)).toBe('@@ -100,20 +105,25 @@');

      // Edge cases
      expect(formatHunkHeader(1, 1, 1, 1)).toBe('@@ -1,1 +1,1 @@');
      expect(formatHunkHeader(1, 0, 1, 5)).toBe('@@ -1,0 +1,5 @@'); // Pure addition
      expect(formatHunkHeader(1, 5, 1, 0)).toBe('@@ -1,5 +1,0 @@'); // Pure deletion
    });

    /**
     * Additional M4 test: computeDiffFromText with various scenarios
     */
    it('test_compute_diff_from_text_scenarios: tests various diff scenarios', () => {
      const vm = new DiffViewerVM({ files: [] });

      // Scenario 1: Single line change
      const result1 = vm.computeDiffFromText({
        oldText: 'old',
        newText: 'new',
      });
      expect(result1.filter(l => l.type === 'hunk')).toHaveLength(1);
      expect(result1.filter(l => l.type === 'deletion')).toHaveLength(1);
      expect(result1.filter(l => l.type === 'addition')).toHaveLength(1);

      // Scenario 2: Multiple additions
      const result2 = vm.computeDiffFromText({
        oldText: 'line 1',
        newText: 'line 1\nline 2\nline 3',
      });
      const additions2 = result2.filter(l => l.type === 'addition');
      expect(additions2.length).toBe(2);

      // Scenario 3: Multiple deletions
      const result3 = vm.computeDiffFromText({
        oldText: 'line 1\nline 2\nline 3',
        newText: 'line 1',
      });
      const deletions3 = result3.filter(l => l.type === 'deletion');
      expect(deletions3.length).toBe(2);

      // Scenario 4: Empty to content (new file)
      const result4 = vm.computeDiffFromText({
        oldText: '',
        newText: 'new content\nmore content',
      });
      expect(result4.filter(l => l.type === 'addition').length).toBeGreaterThan(0);

      // Scenario 5: Content to empty (file deletion)
      const result5 = vm.computeDiffFromText({
        oldText: 'old content\nmore old',
        newText: '',
      });
      expect(result5.filter(l => l.type === 'deletion').length).toBeGreaterThan(0);

      // Scenario 6: No changes
      const result6 = vm.computeDiffFromText({
        oldText: 'same\ncontent',
        newText: 'same\ncontent',
      });
      // No changes means no hunks
      expect(result6.filter(l => l.type === 'hunk')).toHaveLength(0);
    });
  });
});
