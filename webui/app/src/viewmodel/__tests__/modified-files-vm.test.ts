/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Modified Files Panel ViewModel Tests
 *
 * Comprehensive test suite for modified files panel functionality covering:
 * - Initialization with various configurations
 * - Filter query (text search) operations
 * - Status filter operations
 * - Sort order operations
 * - File selection and keyboard navigation
 * - Computed properties (counts, totals, filtered files)
 * - Helper methods (getFileById, getFileByPath)
 * - Reset and update operations
 * - Edge cases (empty files, single file, special characters, etc.)
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect } from 'vitest';
import {
  ModifiedFilesVM,
  type ModifiedFilesConfig,
  type ModifiedFileEntry,
  type FileStatus,
  type StatusFilter,
  type SortOrder,
} from '@agent-harbor/webui-shared/viewmodel/modified-files-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Helper to create a test ModifiedFileEntry fixture.
 */
function createFileEntry(overrides?: Partial<ModifiedFileEntry>): ModifiedFileEntry {
  return {
    id: 'file-1',
    path: 'src/main.ts',
    status: 'modified',
    linesAdded: 10,
    linesRemoved: 5,
    ...overrides,
  };
}

/**
 * Helper to create a test configuration with multiple files.
 */
function createTestConfig(overrides?: Partial<ModifiedFilesConfig>): ModifiedFilesConfig {
  return {
    files: [
      createFileEntry({
        id: 'f1',
        path: 'src/main.ts',
        status: 'modified',
        linesAdded: 10,
        linesRemoved: 5,
      }),
      createFileEntry({
        id: 'f2',
        path: 'src/utils.ts',
        status: 'added',
        linesAdded: 50,
        linesRemoved: 0,
      }),
      createFileEntry({
        id: 'f3',
        path: 'src/helpers.ts',
        status: 'deleted',
        linesAdded: 0,
        linesRemoved: 25,
      }),
      createFileEntry({
        id: 'f4',
        path: 'tests/test.ts',
        status: 'renamed',
        linesAdded: 3,
        linesRemoved: 3,
        oldPath: 'tests/old-test.ts',
      }),
    ],
    ...overrides,
  };
}

/**
 * Helper to create a larger test configuration for sorting/filtering tests.
 */
function createLargeTestConfig(): ModifiedFilesConfig {
  return {
    files: [
      createFileEntry({
        id: 'f1',
        path: 'a-file.ts',
        status: 'added',
        linesAdded: 100,
        linesRemoved: 0,
      }),
      createFileEntry({
        id: 'f2',
        path: 'b-file.ts',
        status: 'modified',
        linesAdded: 50,
        linesRemoved: 20,
      }),
      createFileEntry({
        id: 'f3',
        path: 'c-file.ts',
        status: 'deleted',
        linesAdded: 0,
        linesRemoved: 30,
      }),
      createFileEntry({
        id: 'f4',
        path: 'd-file.ts',
        status: 'renamed',
        linesAdded: 5,
        linesRemoved: 5,
      }),
      createFileEntry({
        id: 'f5',
        path: 'e-file.ts',
        status: 'added',
        linesAdded: 200,
        linesRemoved: 0,
      }),
      createFileEntry({
        id: 'f6',
        path: 'f-file.ts',
        status: 'modified',
        linesAdded: 10,
        linesRemoved: 5,
      }),
    ],
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('Modified Files ViewModel Tests', () => {
  // ---------------------------------------------------------------------------
  // Initialization Tests
  // ---------------------------------------------------------------------------
  describe('Initialization', () => {
    it('test_modified_files_empty_files: initial state with no files', () => {
      // Arrange & Act
      const vm = new ModifiedFilesVM({ files: [] });

      // Assert
      expect(vm.files).toEqual([]);
      expect(vm.hasFiles).toBe(false);
      expect(vm.fileCount).toBe(0);
      expect(vm.filteredFiles).toEqual([]);
      expect(vm.filteredCount).toBe(0);
      expect(vm.selectedFileId).toBeNull();
      expect(vm.selectedFile).toBeNull();
    });

    it('test_modified_files_with_files: initial state with files', () => {
      // Arrange & Act
      const config = createTestConfig();
      const vm = new ModifiedFilesVM(config);

      // Assert
      expect(vm.files).toHaveLength(4);
      expect(vm.hasFiles).toBe(true);
      expect(vm.fileCount).toBe(4);
      expect(vm.filteredFiles).toHaveLength(4);
      expect(vm.filteredCount).toBe(4);
    });

    it('test_modified_files_default_filter: default filter is empty string', () => {
      // Arrange & Act
      const vm = new ModifiedFilesVM({ files: [] });

      // Assert
      expect(vm.filterQuery).toBe('');
    });

    it('test_modified_files_default_status_filter: default status filter is all', () => {
      // Arrange & Act
      const vm = new ModifiedFilesVM({ files: [] });

      // Assert
      expect(vm.statusFilter).toBe('all');
    });

    it('test_modified_files_default_sort: default sort is alphabetical', () => {
      // Arrange & Act
      const vm = new ModifiedFilesVM({ files: [] });

      // Assert
      expect(vm.sortOrder).toBe('alphabetical');
    });

    it('test_modified_files_custom_initial_values: custom initial values in config', () => {
      // Arrange & Act
      const vm = new ModifiedFilesVM({
        files: [],
        initialFilter: 'test',
        initialStatusFilter: 'added',
        initialSortOrder: 'lines-changed',
      });

      // Assert
      expect(vm.filterQuery).toBe('test');
      expect(vm.statusFilter).toBe('added');
      expect(vm.sortOrder).toBe('lines-changed');
    });
  });

  // ---------------------------------------------------------------------------
  // Filter Query Tests
  // ---------------------------------------------------------------------------
  describe('Filter Query', () => {
    it('test_modified_files_filter_by_name: filter files by partial name match', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setFilterQuery('main');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.path).toBe('src/main.ts');
    });

    it('test_modified_files_filter_case_insensitive: filter is case insensitive', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setFilterQuery('MAIN');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.path).toBe('src/main.ts');
    });

    it('test_modified_files_filter_by_path: filter matches full path', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setFilterQuery('src/');

      // Assert
      expect(vm.filteredFiles).toHaveLength(3);
      expect(vm.filteredFiles.every(f => f.path.startsWith('src/'))).toBe(true);
    });

    it('test_modified_files_filter_empty_returns_all: empty filter returns all files', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setFilterQuery('main');
      expect(vm.filteredFiles).toHaveLength(1);

      // Act
      vm.setFilterQuery('');

      // Assert
      expect(vm.filteredFiles).toHaveLength(4);
    });

    it('test_modified_files_filter_no_match: no matches returns empty array', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setFilterQuery('nonexistent');

      // Assert
      expect(vm.filteredFiles).toEqual([]);
      expect(vm.filteredCount).toBe(0);
    });

    it('test_modified_files_clear_filter: clearFilter resets query', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setFilterQuery('main');
      expect(vm.filterQuery).toBe('main');

      // Act
      vm.clearFilter();

      // Assert
      expect(vm.filterQuery).toBe('');
      expect(vm.filteredFiles).toHaveLength(4);
    });
  });

  // ---------------------------------------------------------------------------
  // Status Filter Tests
  // ---------------------------------------------------------------------------
  describe('Status Filter', () => {
    it('test_modified_files_status_all: all shows all files', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setStatusFilter('all');

      // Assert
      expect(vm.filteredFiles).toHaveLength(4);
    });

    it('test_modified_files_status_added: added shows only added files', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setStatusFilter('added');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.status).toBe('added');
    });

    it('test_modified_files_status_modified: modified shows only modified files', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setStatusFilter('modified');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.status).toBe('modified');
    });

    it('test_modified_files_status_deleted: deleted shows only deleted files', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setStatusFilter('deleted');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.status).toBe('deleted');
    });

    it('test_modified_files_status_renamed: renamed shows only renamed files', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setStatusFilter('renamed');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.status).toBe('renamed');
      expect(vm.filteredFiles[0]!.oldPath).toBe('tests/old-test.ts');
    });

    it('test_modified_files_combined_filters: query and status filter combined', () => {
      // Arrange
      const config = createLargeTestConfig();
      const vm = new ModifiedFilesVM(config);

      // Act: Filter by 'file' (all match) and status 'added'
      vm.setFilterQuery('file');
      vm.setStatusFilter('added');

      // Assert
      expect(vm.filteredFiles).toHaveLength(2);
      expect(vm.filteredFiles.every(f => f.status === 'added')).toBe(true);
    });
  });

  // ---------------------------------------------------------------------------
  // Sort Order Tests
  // ---------------------------------------------------------------------------
  describe('Sort Order', () => {
    it('test_modified_files_sort_alphabetical: alphabetical sort by path', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createLargeTestConfig());

      // Act
      vm.setSortOrder('alphabetical');

      // Assert
      const paths = vm.filteredFiles.map(f => f.path);
      expect(paths).toEqual([
        'a-file.ts',
        'b-file.ts',
        'c-file.ts',
        'd-file.ts',
        'e-file.ts',
        'f-file.ts',
      ]);
    });

    it('test_modified_files_sort_status: sort by status (added, modified, deleted, renamed)', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.setSortOrder('status');

      // Assert
      const statuses = vm.filteredFiles.map(f => f.status);
      expect(statuses).toEqual(['added', 'modified', 'deleted', 'renamed']);
    });

    it('test_modified_files_sort_lines_changed: sort by total lines changed (desc)', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createLargeTestConfig());

      // Act
      vm.setSortOrder('lines-changed');

      // Assert
      const files = vm.filteredFiles;
      // e-file: 200+0=200, a-file: 100+0=100, b-file: 50+20=70, c-file: 0+30=30, f-file: 10+5=15, d-file: 5+5=10
      expect(files[0]!.path).toBe('e-file.ts'); // 200 total
      expect(files[1]!.path).toBe('a-file.ts'); // 100 total
      expect(files[2]!.path).toBe('b-file.ts'); // 70 total
      expect(files[3]!.path).toBe('c-file.ts'); // 30 total
      expect(files[4]!.path).toBe('f-file.ts'); // 15 total
      expect(files[5]!.path).toBe('d-file.ts'); // 10 total
    });

    it('test_modified_files_sort_preserves_filter: sort does not affect filter', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setFilterQuery('src');
      const filteredBeforeSort = vm.filteredCount;

      // Act
      vm.setSortOrder('lines-changed');

      // Assert
      expect(vm.filteredCount).toBe(filteredBeforeSort);
      expect(vm.filteredFiles.every(f => f.path.includes('src'))).toBe(true);
    });
  });

  // ---------------------------------------------------------------------------
  // Selection Tests
  // ---------------------------------------------------------------------------
  describe('Selection', () => {
    it('test_modified_files_select_file: selectFile sets selectedFileId', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.selectFile('f1');

      // Assert
      expect(vm.selectedFileId).toBe('f1');
    });

    it('test_modified_files_select_file_by_path: selectFileByPath finds and selects', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.selectFileByPath('src/utils.ts');

      // Assert
      expect(vm.selectedFileId).toBe('f2');
    });

    it('test_modified_files_selected_file: selectedFile returns correct object', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      vm.selectFile('f3');

      // Assert
      expect(vm.selectedFile).not.toBeNull();
      expect(vm.selectedFile!.id).toBe('f3');
      expect(vm.selectedFile!.path).toBe('src/helpers.ts');
      expect(vm.selectedFile!.status).toBe('deleted');
    });

    it('test_modified_files_select_null: selecting null clears selection', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.selectFile('f1');
      expect(vm.selectedFileId).toBe('f1');

      // Act
      vm.selectFile(null);

      // Assert
      expect(vm.selectedFileId).toBeNull();
      expect(vm.selectedFile).toBeNull();
    });

    it('test_modified_files_select_next: selectNextFile moves to next', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setSortOrder('alphabetical');
      // After alphabetical sort: helpers, main, utils, test
      vm.selectFile('f3'); // helpers.ts

      // Act
      vm.selectNextFile();

      // Assert: Should move to main.ts (f1)
      expect(vm.selectedFileId).toBe('f1');
    });

    it('test_modified_files_select_prev: selectPrevFile moves to previous', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setSortOrder('alphabetical');
      // After alphabetical sort: helpers, main, utils, test
      vm.selectFile('f1'); // main.ts

      // Act
      vm.selectPrevFile();

      // Assert: Should move to helpers.ts (f3)
      expect(vm.selectedFileId).toBe('f3');
    });

    it('test_modified_files_select_next_wraps: next at end goes to first', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setSortOrder('alphabetical');
      // After alphabetical sort: helpers, main, utils, test
      vm.selectFile('f4'); // test.ts (last)

      // Act
      vm.selectNextFile();

      // Assert: Should wrap to helpers.ts (f3, first)
      expect(vm.selectedFileId).toBe('f3');
    });

    it('test_modified_files_select_prev_wraps: prev at start goes to last', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setSortOrder('alphabetical');
      // After alphabetical sort: helpers, main, utils, test
      vm.selectFile('f3'); // helpers.ts (first)

      // Act
      vm.selectPrevFile();

      // Assert: Should wrap to test.ts (f4, last)
      expect(vm.selectedFileId).toBe('f4');
    });
  });

  // ---------------------------------------------------------------------------
  // Computed Properties Tests
  // ---------------------------------------------------------------------------
  describe('Computed Properties', () => {
    it('test_modified_files_has_files: hasFiles computed correctly', () => {
      // Arrange & Assert: No files
      const vmEmpty = new ModifiedFilesVM({ files: [] });
      expect(vmEmpty.hasFiles).toBe(false);

      // Arrange & Assert: With files
      const vmWithFiles = new ModifiedFilesVM(createTestConfig());
      expect(vmWithFiles.hasFiles).toBe(true);
    });

    it('test_modified_files_file_count: fileCount returns total', () => {
      // Arrange & Assert: No files
      const vmEmpty = new ModifiedFilesVM({ files: [] });
      expect(vmEmpty.fileCount).toBe(0);

      // Arrange & Assert: With files
      const vmWithFiles = new ModifiedFilesVM(createTestConfig());
      expect(vmWithFiles.fileCount).toBe(4);
    });

    it('test_modified_files_filtered_count: filteredCount returns filtered count', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act & Assert: No filter
      expect(vm.filteredCount).toBe(4);

      // Act & Assert: With filter
      vm.setFilterQuery('main');
      expect(vm.filteredCount).toBe(1);
    });

    it('test_modified_files_total_lines_added: totalLinesAdded sums correctly', () => {
      // Arrange: Files with 10, 50, 0, 3 lines added = 63 total
      const vm = new ModifiedFilesVM(createTestConfig());

      // Assert
      expect(vm.totalLinesAdded).toBe(63);
    });

    it('test_modified_files_total_lines_removed: totalLinesRemoved sums correctly', () => {
      // Arrange: Files with 5, 0, 25, 3 lines removed = 33 total
      const vm = new ModifiedFilesVM(createTestConfig());

      // Assert
      expect(vm.totalLinesRemoved).toBe(33);
    });

    it('test_modified_files_status_counts: addedCount, modifiedCount, deletedCount, renamedCount', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Assert
      expect(vm.addedCount).toBe(1);
      expect(vm.modifiedCount).toBe(1);
      expect(vm.deletedCount).toBe(1);
      expect(vm.renamedCount).toBe(1);
    });
  });

  // ---------------------------------------------------------------------------
  // Helper Method Tests
  // ---------------------------------------------------------------------------
  describe('Helper Methods', () => {
    it('test_modified_files_get_by_id: getFileById returns correct file', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      const file = vm.getFileById('f2');

      // Assert
      expect(file).not.toBeUndefined();
      expect(file!.id).toBe('f2');
      expect(file!.path).toBe('src/utils.ts');
    });

    it('test_modified_files_get_by_path: getFileByPath returns correct file', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      const file = vm.getFileByPath('src/helpers.ts');

      // Assert
      expect(file).not.toBeUndefined();
      expect(file!.id).toBe('f3');
      expect(file!.path).toBe('src/helpers.ts');
    });

    it('test_modified_files_get_by_id_not_found: getFileById returns undefined for unknown', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      const file = vm.getFileById('nonexistent');

      // Assert
      expect(file).toBeUndefined();
    });

    it('test_modified_files_get_by_path_not_found: getFileByPath returns undefined for unknown', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());

      // Act
      const file = vm.getFileByPath('nonexistent/path.ts');

      // Assert
      expect(file).toBeUndefined();
    });
  });

  // ---------------------------------------------------------------------------
  // Reset and Update Tests
  // ---------------------------------------------------------------------------
  describe('Reset and Update', () => {
    it('test_modified_files_reset_filters: resetFilters clears all filters', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setFilterQuery('main');
      vm.setStatusFilter('added');
      vm.setSortOrder('lines-changed');

      // Act
      vm.resetFilters();

      // Assert
      expect(vm.filterQuery).toBe('');
      expect(vm.statusFilter).toBe('all');
      expect(vm.sortOrder).toBe('alphabetical');
    });

    it('test_modified_files_update_files: updateFiles replaces file list', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      expect(vm.fileCount).toBe(4);

      // Act
      vm.updateFiles([
        createFileEntry({ id: 'new-1', path: 'new/file1.ts' }),
        createFileEntry({ id: 'new-2', path: 'new/file2.ts' }),
      ]);

      // Assert
      expect(vm.fileCount).toBe(2);
      expect(vm.files[0]!.id).toBe('new-1');
      expect(vm.files[1]!.id).toBe('new-2');
    });

    it('test_modified_files_update_preserves_selection: update keeps selection if file still exists', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.selectFile('f1');
      expect(vm.selectedFileId).toBe('f1');

      // Act: Update with f1 still present
      vm.updateFiles([
        createFileEntry({ id: 'f1', path: 'src/main.ts', status: 'modified' }),
        createFileEntry({ id: 'new-file', path: 'new/file.ts' }),
      ]);

      // Assert: Selection preserved
      expect(vm.selectedFileId).toBe('f1');
    });

    it('test_modified_files_update_clears_stale_selection: update clears selection if file removed', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.selectFile('f1');
      expect(vm.selectedFileId).toBe('f1');

      // Act: Update without f1
      vm.updateFiles([
        createFileEntry({ id: 'f2', path: 'src/utils.ts' }),
        createFileEntry({ id: 'f3', path: 'src/helpers.ts' }),
      ]);

      // Assert: Selection cleared
      expect(vm.selectedFileId).toBeNull();
    });
  });

  // ---------------------------------------------------------------------------
  // Edge Cases
  // ---------------------------------------------------------------------------
  describe('Edge Cases', () => {
    it('test_modified_files_empty_list: all operations safe with no files', () => {
      // Arrange
      const vm = new ModifiedFilesVM({ files: [] });

      // Act: All operations should be safe
      vm.setFilterQuery('test');
      vm.setStatusFilter('added');
      vm.setSortOrder('lines-changed');
      vm.selectFile('nonexistent');
      vm.selectFileByPath('nonexistent');
      vm.selectNextFile();
      vm.selectPrevFile();
      vm.clearFilter();
      vm.resetFilters();
      vm.updateFiles([]);

      // Assert
      expect(vm.filteredFiles).toEqual([]);
      expect(vm.selectedFileId).toBeNull();
      expect(vm.totalLinesAdded).toBe(0);
      expect(vm.totalLinesRemoved).toBe(0);
      expect(vm.addedCount).toBe(0);
      expect(vm.modifiedCount).toBe(0);
      expect(vm.deletedCount).toBe(0);
      expect(vm.renamedCount).toBe(0);
    });

    it('test_modified_files_single_file: navigation with single file', () => {
      // Arrange
      const vm = new ModifiedFilesVM({
        files: [createFileEntry({ id: 'only', path: 'only-file.ts' })],
      });

      // Act: Select the only file
      vm.selectFile('only');
      expect(vm.selectedFileId).toBe('only');

      // Act: Navigate next (should wrap to self)
      vm.selectNextFile();
      expect(vm.selectedFileId).toBe('only');

      // Act: Navigate prev (should wrap to self)
      vm.selectPrevFile();
      expect(vm.selectedFileId).toBe('only');
    });

    it('test_modified_files_all_same_status: filtering when all files have same status', () => {
      // Arrange: All files are 'modified'
      const vm = new ModifiedFilesVM({
        files: [
          createFileEntry({ id: 'f1', path: 'file1.ts', status: 'modified' }),
          createFileEntry({ id: 'f2', path: 'file2.ts', status: 'modified' }),
          createFileEntry({ id: 'f3', path: 'file3.ts', status: 'modified' }),
        ],
      });

      // Act & Assert: Filter by modified shows all
      vm.setStatusFilter('modified');
      expect(vm.filteredCount).toBe(3);

      // Act & Assert: Filter by added shows none
      vm.setStatusFilter('added');
      expect(vm.filteredCount).toBe(0);
    });

    it('test_modified_files_very_long_paths: handle files with very long paths', () => {
      // Arrange
      const longPath = 'src/' + 'very/deep/'.repeat(50) + 'file.ts';
      const vm = new ModifiedFilesVM({
        files: [createFileEntry({ id: 'long', path: longPath })],
      });

      // Act
      vm.setFilterQuery('deep');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      expect(vm.filteredFiles[0]!.path).toBe(longPath);
    });

    it('test_modified_files_special_chars_in_path: handle special characters in paths', () => {
      // Arrange
      const vm = new ModifiedFilesVM({
        files: [
          createFileEntry({ id: 'f1', path: 'src/file-with-dash.ts' }),
          createFileEntry({ id: 'f2', path: 'src/file_with_underscore.ts' }),
          createFileEntry({ id: 'f3', path: 'src/file.with.dots.ts' }),
          createFileEntry({ id: 'f4', path: 'src/file with spaces.ts' }),
          createFileEntry({ id: 'f5', path: 'src/file@special#chars.ts' }),
        ],
      });

      // Act & Assert: Search for dash
      vm.setFilterQuery('-');
      expect(vm.filteredCount).toBe(1);
      expect(vm.filteredFiles[0]!.path).toBe('src/file-with-dash.ts');

      // Act & Assert: Search for underscore
      vm.setFilterQuery('_');
      expect(vm.filteredCount).toBe(1);
      expect(vm.filteredFiles[0]!.path).toBe('src/file_with_underscore.ts');

      // Act & Assert: Search for space
      vm.setFilterQuery(' ');
      expect(vm.filteredCount).toBe(1);
      expect(vm.filteredFiles[0]!.path).toBe('src/file with spaces.ts');

      // Act & Assert: Search for @
      vm.setFilterQuery('@');
      expect(vm.filteredCount).toBe(1);
      expect(vm.filteredFiles[0]!.path).toBe('src/file@special#chars.ts');
    });

    it('test_modified_files_duplicate_paths: handle (or allow) duplicate paths', () => {
      // Note: The ViewModel does not enforce uniqueness - that's the responsibility
      // of the data source. This test verifies the VM handles duplicates gracefully.
      const vm = new ModifiedFilesVM({
        files: [
          createFileEntry({ id: 'f1', path: 'src/file.ts', status: 'modified' }),
          createFileEntry({ id: 'f2', path: 'src/file.ts', status: 'added' }), // Same path, different ID
        ],
      });

      // Assert: Both files are present
      expect(vm.fileCount).toBe(2);
      expect(vm.filteredCount).toBe(2);

      // Assert: getFileByPath returns the first match
      const file = vm.getFileByPath('src/file.ts');
      expect(file!.id).toBe('f1');

      // Assert: selectFileByPath selects the first match
      vm.selectFileByPath('src/file.ts');
      expect(vm.selectedFileId).toBe('f1');
    });

    it('test_modified_files_select_next_no_selection: selectNextFile with no selection selects first', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setSortOrder('alphabetical');
      expect(vm.selectedFileId).toBeNull();

      // Act
      vm.selectNextFile();

      // Assert: First file in alphabetical order is helpers.ts (f3)
      expect(vm.selectedFileId).toBe('f3');
    });

    it('test_modified_files_select_prev_no_selection: selectPrevFile with no selection selects last', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setSortOrder('alphabetical');
      expect(vm.selectedFileId).toBeNull();

      // Act
      vm.selectPrevFile();

      // Assert: Last file in alphabetical order is test.ts (f4)
      expect(vm.selectedFileId).toBe('f4');
    });

    it('test_modified_files_select_next_not_in_filtered: selectNextFile when selection not in filtered list', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.selectFile('f1'); // main.ts is modified
      expect(vm.selectedFileId).toBe('f1');

      // Act: Filter to only added files (f2)
      vm.setStatusFilter('added');
      vm.selectNextFile(); // f1 is not in filtered list

      // Assert: Should select first in filtered list (f2)
      expect(vm.selectedFileId).toBe('f2');
    });

    it('test_modified_files_select_prev_not_in_filtered: selectPrevFile when selection not in filtered list', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.selectFile('f1'); // main.ts is modified

      // Act: Filter to only deleted files (f3)
      vm.setStatusFilter('deleted');
      vm.selectPrevFile(); // f1 is not in filtered list

      // Assert: Should select last in filtered list (f3)
      expect(vm.selectedFileId).toBe('f3');
    });

    it('test_modified_files_totals_empty: totals are 0 with no files', () => {
      // Arrange
      const vm = new ModifiedFilesVM({ files: [] });

      // Assert
      expect(vm.totalLinesAdded).toBe(0);
      expect(vm.totalLinesRemoved).toBe(0);
    });

    it('test_modified_files_select_file_by_path_not_found: selectFileByPath with nonexistent path', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.selectFile('f1');
      expect(vm.selectedFileId).toBe('f1');

      // Act
      vm.selectFileByPath('nonexistent/path.ts');

      // Assert: Selection unchanged
      expect(vm.selectedFileId).toBe('f1');
    });

    it('test_modified_files_filter_query_preserved_on_sort_change: changing sort preserves filter query', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setFilterQuery('main');
      expect(vm.filterQuery).toBe('main');

      // Act
      vm.setSortOrder('lines-changed');

      // Assert
      expect(vm.filterQuery).toBe('main');
      expect(vm.filteredCount).toBe(1);
    });

    it('test_modified_files_status_filter_preserved_on_sort_change: changing sort preserves status filter', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setStatusFilter('added');
      expect(vm.statusFilter).toBe('added');

      // Act
      vm.setSortOrder('lines-changed');

      // Assert
      expect(vm.statusFilter).toBe('added');
      expect(vm.filteredCount).toBe(1);
    });

    it('test_modified_files_renamed_file_with_old_path: renamed files preserve oldPath', () => {
      // Arrange
      const vm = new ModifiedFilesVM(createTestConfig());
      vm.setStatusFilter('renamed');

      // Assert
      expect(vm.filteredFiles).toHaveLength(1);
      const renamedFile = vm.filteredFiles[0]!;
      expect(renamedFile.status).toBe('renamed');
      expect(renamedFile.oldPath).toBe('tests/old-test.ts');
      expect(renamedFile.path).toBe('tests/test.ts');
    });

    it('test_modified_files_large_line_counts: handles large line count values', () => {
      // Arrange
      const vm = new ModifiedFilesVM({
        files: [
          createFileEntry({ id: 'f1', path: 'huge.ts', linesAdded: 1000000, linesRemoved: 500000 }),
        ],
      });

      // Assert
      expect(vm.totalLinesAdded).toBe(1000000);
      expect(vm.totalLinesRemoved).toBe(500000);
    });

    it('test_modified_files_zero_line_changes: handles files with zero lines changed', () => {
      // Arrange
      const vm = new ModifiedFilesVM({
        files: [createFileEntry({ id: 'f1', path: 'empty.ts', linesAdded: 0, linesRemoved: 0 })],
      });

      // Assert
      expect(vm.totalLinesAdded).toBe(0);
      expect(vm.totalLinesRemoved).toBe(0);

      // Sort by lines changed should still work
      vm.setSortOrder('lines-changed');
      expect(vm.filteredFiles).toHaveLength(1);
    });
  });

  // ---------------------------------------------------------------------------
  // Type Safety Tests (compile-time checks, but good to document)
  // ---------------------------------------------------------------------------
  describe('Type Safety', () => {
    it('test_modified_files_file_status_type: FileStatus is constrained enum', () => {
      // This test documents the valid FileStatus values
      const validStatuses: FileStatus[] = ['added', 'modified', 'deleted', 'renamed'];
      expect(validStatuses).toHaveLength(4);
    });

    it('test_modified_files_status_filter_type: StatusFilter includes all status and all', () => {
      // This test documents the valid StatusFilter values
      const validFilters: StatusFilter[] = ['all', 'added', 'modified', 'deleted', 'renamed'];
      expect(validFilters).toHaveLength(5);
    });

    it('test_modified_files_sort_order_type: SortOrder is constrained enum', () => {
      // This test documents the valid SortOrder values
      const validOrders: SortOrder[] = ['alphabetical', 'status', 'lines-changed'];
      expect(validOrders).toHaveLength(3);
    });
  });
});
