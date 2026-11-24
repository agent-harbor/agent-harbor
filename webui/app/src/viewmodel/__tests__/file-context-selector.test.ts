/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M17: File Context Selector ViewModel Tests
 *
 * Comprehensive test suite for file context selector functionality covering:
 * - Fuzzy search filtering (case-insensitive, partial matching)
 * - Token count calculation for selected files
 * - Batch directory selection (select all files in directory)
 * - Inclusion mode switching (full file, sections, line ranges)
 * - File preview state expansion
 * - Edge cases (empty query, no matches, large file counts)
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect } from 'vitest';
import {
  FileContextSelectorVM,
  type FileContextConfig,
  type FileEntry,
  type InclusionMode,
} from '@agent-harbor/webui-shared/viewmodel/file-context-selector-vm';

/**
 * Helper to create a test file entry fixture
 */
function createFileEntry(
  path: string,
  sizeBytes: number,
  overrides?: Partial<FileEntry>,
): FileEntry {
  return {
    path,
    sizeBytes,
    lineCount: undefined,
    content: undefined,
    ...overrides,
  };
}

/**
 * Helper to create a test configuration fixture
 */
function createTestConfig(overrides?: Partial<FileContextConfig>): FileContextConfig {
  return {
    availableFiles: [
      createFileEntry('src/main.ts', 1000),
      createFileEntry('src/utils.ts', 500),
      createFileEntry('src/components/Button.tsx', 750),
      createFileEntry('src/components/Input.tsx', 600),
      createFileEntry('tests/main.test.ts', 400),
      createFileEntry('README.md', 2000),
      createFileEntry('docs/api.md', 1500),
    ],
    onSelectionChange: () => {},
    tokenEstimationFactor: 4, // 1 token ≈ 4 bytes
    ...overrides,
  };
}

describe('M17: File Context Selector ViewModel Tests', () => {
  describe('Fuzzy Search Filtering', () => {
    it('test_file_context_fuzzy_search: verifies query filters file list correctly', () => {
      // Arrange: Create selector with files
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Search for "main"
      selector.updateSearchQuery('main');

      // Assert: Should match files containing "main"
      const filtered = selector.filteredFiles;
      expect(filtered).toHaveLength(2);
      expect(filtered.map(f => f.path)).toEqual(
        expect.arrayContaining(['src/main.ts', 'tests/main.test.ts']),
      );
    });

    it('test_file_context_fuzzy_search_case_insensitive: verifies case-insensitive matching', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Search with mixed case
      selector.updateSearchQuery('BUTTON');

      // Assert: Should match Button.tsx (case-insensitive)
      const filtered = selector.filteredFiles;
      expect(filtered).toHaveLength(1);
      expect(filtered[0]!.path).toBe('src/components/Button.tsx');
    });

    it('test_file_context_fuzzy_search_partial_match: verifies partial path matching', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Search for partial path
      selector.updateSearchQuery('components');

      // Assert: Should match both files in components directory
      const filtered = selector.filteredFiles;
      expect(filtered).toHaveLength(2);
      expect(filtered.map(f => f.path)).toEqual(
        expect.arrayContaining(['src/components/Button.tsx', 'src/components/Input.tsx']),
      );
    });

    it('test_file_context_fuzzy_search_empty_query: verifies empty query shows all files', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Set empty query
      selector.updateSearchQuery('');

      // Assert: Should return all files
      expect(selector.filteredFiles).toHaveLength(config.availableFiles.length);
    });

    it('test_file_context_fuzzy_search_no_matches: verifies no matches returns empty array', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Search for non-existent file
      selector.updateSearchQuery('nonexistent.xyz');

      // Assert: Should return empty array
      expect(selector.filteredFiles).toHaveLength(0);
    });

    it('test_file_context_fuzzy_search_whitespace_trimming: verifies query is trimmed', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Search with leading/trailing whitespace
      selector.updateSearchQuery('  main  ');

      // Assert: Should match as if query was "main"
      const filtered = selector.filteredFiles;
      expect(filtered).toHaveLength(2);
      expect(filtered.map(f => f.path)).toEqual(
        expect.arrayContaining(['src/main.ts', 'tests/main.test.ts']),
      );
    });
  });

  describe('Token Count Calculation', () => {
    it('test_file_context_token_calculation: verifies token count for selected files', () => {
      // Arrange: Create selector with known file sizes
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select files with total size 1000 + 500 = 1500 bytes
      selector.toggleFile('src/main.ts');
      selector.toggleFile('src/utils.ts');

      // Assert: Token estimation should be 1500 / 4 = 375 tokens
      expect(selector.totalTokens).toBe(375);
    });

    it('test_file_context_token_calculation_no_selection: verifies zero tokens when nothing selected', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: No selection
      // Assert
      expect(selector.totalTokens).toBe(0);
      expect(selector.selectedFiles).toHaveLength(0);
    });

    it('test_file_context_token_calculation_all_files: verifies token count for all files', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select all files (total: 1000 + 500 + 750 + 600 + 400 + 2000 + 1500 = 6750 bytes)
      config.availableFiles.forEach(file => selector.toggleFile(file.path));

      // Assert: Token estimation should be 6750 / 4 = 1687.5 → 1687 (floor)
      expect(selector.totalTokens).toBe(1687);
    });

    it('test_file_context_token_calculation_custom_factor: verifies custom estimation factor', () => {
      // Arrange: Create selector with different token estimation factor
      const config = createTestConfig({ tokenEstimationFactor: 3 }); // More accurate (3 bytes per token)
      const selector = new FileContextSelectorVM(config);

      // Act: Select file with 1000 bytes
      selector.toggleFile('src/main.ts');

      // Assert: Token estimation should be 1000 / 3 = 333.33 → 333 (floor)
      expect(selector.totalTokens).toBe(333);
    });

    it('test_file_context_per_file_token_count: verifies per-file token counts', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select multiple files
      selector.toggleFile('src/main.ts'); // 1000 bytes / 4 = 250 tokens
      selector.toggleFile('src/utils.ts'); // 500 bytes / 4 = 125 tokens

      // Assert: Per-file token counts should be available
      const tokens = selector.getFileTokens('src/main.ts');
      expect(tokens).toBe(250);

      const tokens2 = selector.getFileTokens('src/utils.ts');
      expect(tokens2).toBe(125);
    });
  });

  describe('Batch Directory Selection', () => {
    it('test_file_context_batch_operations: verifies directory selection includes all files', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select entire "src/components" directory
      selector.selectDirectory('src/components');

      // Assert: Both component files should be selected
      expect(selector.selectedFiles).toHaveLength(2);
      expect(selector.selectedFiles.map(f => f.path)).toEqual(
        expect.arrayContaining(['src/components/Button.tsx', 'src/components/Input.tsx']),
      );
    });

    it('test_file_context_batch_operations_top_level: verifies selecting top-level directory', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select entire "src" directory
      selector.selectDirectory('src');

      // Assert: All files under src/ should be selected
      expect(selector.selectedFiles).toHaveLength(4);
      expect(selector.selectedFiles.map(f => f.path)).toEqual(
        expect.arrayContaining([
          'src/main.ts',
          'src/utils.ts',
          'src/components/Button.tsx',
          'src/components/Input.tsx',
        ]),
      );
    });

    it('test_file_context_batch_operations_deselect: verifies deselecting directory', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select then deselect directory
      selector.selectDirectory('src/components');
      expect(selector.selectedFiles).toHaveLength(2);

      selector.deselectDirectory('src/components');

      // Assert: All files should be deselected
      expect(selector.selectedFiles).toHaveLength(0);
    });

    it('test_file_context_batch_operations_clear: verifies clearing all selections', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select multiple files and directories, then clear
      selector.selectDirectory('src');
      selector.toggleFile('README.md');
      expect(selector.selectedFiles.length).toBeGreaterThan(0);

      selector.clearSelection();

      // Assert: All selections cleared
      expect(selector.selectedFiles).toHaveLength(0);
    });

    it('test_file_context_batch_operations_nonexistent_directory: verifies selecting nonexistent directory is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select nonexistent directory
      selector.selectDirectory('nonexistent/path');

      // Assert: No files selected
      expect(selector.selectedFiles).toHaveLength(0);
    });
  });

  describe('Inclusion Mode Switching', () => {
    it('test_file_context_inclusion_modes: verifies different file inclusion strategies', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select file and verify default mode
      selector.toggleFile('src/main.ts');

      // Assert: Default mode should be 'full'
      expect(selector.getInclusionMode('src/main.ts')).toBe('full');
    });

    it('test_file_context_inclusion_mode_full: verifies full file mode', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select file with full mode
      selector.toggleFile('src/main.ts');
      selector.setInclusionMode('src/main.ts', 'full');

      // Assert
      const strategy = selector.getInclusionStrategy('src/main.ts');
      expect(strategy).toEqual({
        mode: 'full',
      });
    });

    it('test_file_context_inclusion_mode_sections: verifies sections mode', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select file with sections mode
      selector.toggleFile('README.md');
      selector.setInclusionMode('README.md', 'sections', ['## Installation', '## Usage']);

      // Assert
      const strategy = selector.getInclusionStrategy('README.md');
      expect(strategy).toEqual({
        mode: 'sections',
        sections: ['## Installation', '## Usage'],
      });
    });

    it('test_file_context_inclusion_mode_range: verifies line range mode', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select file with line range mode
      selector.toggleFile('src/main.ts');
      selector.setInclusionMode('src/main.ts', 'range', undefined, { start: 10, end: 50 });

      // Assert
      const strategy = selector.getInclusionStrategy('src/main.ts');
      expect(strategy).toEqual({
        mode: 'range',
        lineRange: { start: 10, end: 50 },
      });
    });

    it('test_file_context_inclusion_mode_switch: verifies switching between modes', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select file and switch modes
      selector.toggleFile('src/main.ts');
      expect(selector.getInclusionMode('src/main.ts')).toBe('full');

      selector.setInclusionMode('src/main.ts', 'range', undefined, { start: 1, end: 10 });
      expect(selector.getInclusionMode('src/main.ts')).toBe('range');

      selector.setInclusionMode('src/main.ts', 'sections', ['function main()']);
      expect(selector.getInclusionMode('src/main.ts')).toBe('sections');

      selector.setInclusionMode('src/main.ts', 'full');
      expect(selector.getInclusionMode('src/main.ts')).toBe('full');
    });

    it('test_file_context_inclusion_mode_validation: verifies invalid mode is rejected', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Select file
      selector.toggleFile('src/main.ts');

      // Act & Assert: Invalid mode should throw or no-op
      // For this implementation, we'll expect it to throw
      expect(() => {
        selector.setInclusionMode('src/main.ts', 'invalid' as InclusionMode);
      }).toThrow();
    });

    it('test_file_context_inclusion_mode_unselected_file: verifies setting mode on unselected file is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Set mode on unselected file
      selector.setInclusionMode('src/main.ts', 'sections', ['test']);

      // Assert: File should not be selected
      expect(selector.selectedFiles).toHaveLength(0);
      expect(selector.getInclusionMode('src/main.ts')).toBeUndefined();
    });
  });

  describe('File Preview State', () => {
    it('test_file_context_preview_state_expansion: verifies file preview expansion state', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Toggle preview for file
      selector.togglePreview('src/main.ts');

      // Assert: Preview should be expanded
      expect(selector.isPreviewExpanded('src/main.ts')).toBe(true);

      // Act: Toggle again
      selector.togglePreview('src/main.ts');

      // Assert: Preview should be collapsed
      expect(selector.isPreviewExpanded('src/main.ts')).toBe(false);
    });

    it('test_file_context_preview_multiple_files: verifies multiple previews can be expanded', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Expand multiple previews
      selector.togglePreview('src/main.ts');
      selector.togglePreview('src/utils.ts');
      selector.togglePreview('README.md');

      // Assert: All should be expanded
      expect(selector.isPreviewExpanded('src/main.ts')).toBe(true);
      expect(selector.isPreviewExpanded('src/utils.ts')).toBe(true);
      expect(selector.isPreviewExpanded('README.md')).toBe(true);
      expect(selector.expandedPreviews).toHaveLength(3);
    });

    it('test_file_context_preview_collapse_all: verifies collapsing all previews', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Expand multiple previews, then collapse all
      selector.togglePreview('src/main.ts');
      selector.togglePreview('src/utils.ts');
      expect(selector.expandedPreviews).toHaveLength(2);

      selector.collapseAllPreviews();

      // Assert: All should be collapsed
      expect(selector.expandedPreviews).toHaveLength(0);
      expect(selector.isPreviewExpanded('src/main.ts')).toBe(false);
      expect(selector.isPreviewExpanded('src/utils.ts')).toBe(false);
    });

    it('test_file_context_preview_nonexistent_file: verifies preview state for nonexistent file is false', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act & Assert: Nonexistent file preview should be false
      expect(selector.isPreviewExpanded('nonexistent.ts')).toBe(false);
    });
  });

  describe('File Selection State', () => {
    it('test_file_context_toggle_file_select: verifies toggling file selection', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Toggle file on
      selector.toggleFile('src/main.ts');

      // Assert: File should be selected
      expect(selector.isFileSelected('src/main.ts')).toBe(true);
      expect(selector.selectedFiles).toHaveLength(1);

      // Act: Toggle file off
      selector.toggleFile('src/main.ts');

      // Assert: File should be deselected
      expect(selector.isFileSelected('src/main.ts')).toBe(false);
      expect(selector.selectedFiles).toHaveLength(0);
    });

    it('test_file_context_select_callback: verifies selection change callback is invoked', () => {
      // Arrange
      let callbackInvoked = false;
      let selectedPaths: string[] = [];
      const config = createTestConfig({
        onSelectionChange: (paths: string[]) => {
          callbackInvoked = true;
          selectedPaths = paths;
        },
      });
      const selector = new FileContextSelectorVM(config);

      // Act: Toggle file
      selector.toggleFile('src/main.ts');

      // Assert: Callback should be invoked with selected path
      expect(callbackInvoked).toBe(true);
      expect(selectedPaths).toEqual(['src/main.ts']);
    });

    it('test_file_context_select_nonexistent_file: verifies selecting nonexistent file is no-op', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Toggle nonexistent file
      selector.toggleFile('nonexistent.ts');

      // Assert: No files selected
      expect(selector.selectedFiles).toHaveLength(0);
    });
  });

  describe('Edge Cases', () => {
    it('test_file_context_empty_file_list: verifies handling empty file list', () => {
      // Arrange: Create selector with no files
      const config = createTestConfig({ availableFiles: [] });
      const selector = new FileContextSelectorVM(config);

      // Act: Search
      selector.updateSearchQuery('main');

      // Assert: Should return empty array
      expect(selector.filteredFiles).toHaveLength(0);
      expect(selector.totalTokens).toBe(0);
    });

    it('test_file_context_large_file_count: verifies performance with large file list', () => {
      // Arrange: Create selector with 1000 files
      const largeFileList: FileEntry[] = Array.from({ length: 1000 }, (_, i) =>
        createFileEntry(`src/file${i}.ts`, 500),
      );
      const config = createTestConfig({ availableFiles: largeFileList });
      const selector = new FileContextSelectorVM(config);

      // Act: Search should filter quickly
      selector.updateSearchQuery('file5');

      // Assert: Should filter correctly (file5, file50-59, file500-599)
      const filtered = selector.filteredFiles;
      expect(filtered.length).toBeGreaterThan(0);
      expect(filtered.every(f => f.path.includes('file5'))).toBe(true);
    });

    it('test_file_context_special_characters_in_path: verifies handling special characters', () => {
      // Arrange: Create selector with files containing special characters
      const config = createTestConfig({
        availableFiles: [
          createFileEntry('src/file-with-dashes.ts', 500),
          createFileEntry('src/file_with_underscores.ts', 500),
          createFileEntry('src/file.with.dots.ts', 500),
          createFileEntry('src/file (with) parens.ts', 500),
        ],
      });
      const selector = new FileContextSelectorVM(config);

      // Act: Search for files with special characters
      selector.updateSearchQuery('file-with');

      // Assert: Should match correctly
      expect(selector.filteredFiles).toHaveLength(1);
      expect(selector.filteredFiles[0]!.path).toBe('src/file-with-dashes.ts');
    });

    it('test_file_context_zero_byte_files: verifies handling zero-byte files', () => {
      // Arrange: Create selector with zero-byte file
      const config = createTestConfig({
        availableFiles: [createFileEntry('empty.txt', 0), createFileEntry('src/main.ts', 1000)],
      });
      const selector = new FileContextSelectorVM(config);

      // Act: Select zero-byte file
      selector.toggleFile('empty.txt');

      // Assert: Token count should be 0
      expect(selector.getFileTokens('empty.txt')).toBe(0);
      expect(selector.totalTokens).toBe(0);
    });

    it('test_file_context_duplicate_paths: verifies handling duplicate file paths', () => {
      // Arrange: Create selector with duplicate paths (should not happen in practice)
      const config = createTestConfig({
        availableFiles: [
          createFileEntry('src/main.ts', 1000),
          createFileEntry('src/main.ts', 1000), // Duplicate
        ],
      });
      const selector = new FileContextSelectorVM(config);

      // Act: Toggle file
      selector.toggleFile('src/main.ts');

      // Assert: Should handle gracefully (only one selection)
      expect(selector.selectedFiles).toHaveLength(1);
    });
  });

  describe('State Invariants', () => {
    it('test_file_context_state_consistency: verifies state remains consistent across operations', () => {
      // Arrange
      const config = createTestConfig();
      const selector = new FileContextSelectorVM(config);

      // Act: Perform complex sequence of operations
      selector.updateSearchQuery('src');
      selector.toggleFile('src/main.ts');
      selector.togglePreview('src/main.ts');
      selector.setInclusionMode('src/main.ts', 'range', undefined, { start: 1, end: 10 });
      selector.selectDirectory('src/components');
      selector.toggleFile('src/main.ts'); // Deselect
      selector.clearSelection();

      // Assert: State should be consistent
      expect(selector.selectedFiles).toHaveLength(0);
      expect(selector.totalTokens).toBe(0);
      expect(selector.filteredFiles.length).toBeGreaterThan(0); // Search query still active
    });

    it('test_file_context_immutable_file_list: verifies available files list is not mutated', () => {
      // Arrange
      const originalFiles = [
        createFileEntry('src/main.ts', 1000),
        createFileEntry('src/utils.ts', 500),
      ];
      const config = createTestConfig({ availableFiles: originalFiles });
      const selector = new FileContextSelectorVM(config);

      // Act: Perform operations
      selector.toggleFile('src/main.ts');
      selector.selectDirectory('src');

      // Assert: Original file list should not be mutated
      expect(config.availableFiles).toHaveLength(2);
      expect(config.availableFiles[0]!.path).toBe('src/main.ts');
    });
  });
});
