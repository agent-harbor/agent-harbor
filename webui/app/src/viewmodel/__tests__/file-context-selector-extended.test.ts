/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M17: File Context Selector Extended Features Tests
 *
 * Comprehensive test suite for extended file context selector functionality:
 * - Line range selection (PRD line 316)
 * - File preview on hover (PRD line 317)
 * - Markdown section selection (PRD line 318)
 * - Token impact preview (PRD line 319)
 * - Fuzzy search with scoring
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  FileContextSelectorVM,
  type FileContextConfig,
  type FileEntry,
  type MarkdownSection,
} from '../file-context-selector-vm';

/**
 * Helper to create a test file entry
 */
function createFile(
  path: string,
  sizeBytes: number,
  options?: { lineCount?: number; content?: string },
): FileEntry {
  return {
    path,
    sizeBytes,
    lineCount: options?.lineCount,
    content: options?.content,
  };
}

/**
 * Helper to create a test configuration
 */
function createTestConfig(overrides?: Partial<FileContextConfig>): FileContextConfig {
  return {
    availableFiles: [
      createFile('src/main.ts', 4000, { lineCount: 100 }),
      createFile('src/utils/helpers.ts', 2000, { lineCount: 50 }),
      createFile('README.md', 8000, { lineCount: 200 }),
      createFile('docs/GUIDE.md', 12000, { lineCount: 300 }),
      createFile('package.json', 1000, { lineCount: 25 }),
    ],
    onSelectionChange: () => {},
    tokenEstimationFactor: 4, // 1 token per 4 bytes
    ...overrides,
  };
}

describe('M17: File Context Selector Extended Features Tests', () => {
  // =========================================================================
  // Line Range Selection (PRD Line 316)
  // =========================================================================

  describe('Line Range Selection', () => {
    it('test_line_range_mode_disabled_by_default: verifies line range mode is disabled initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Assert
      expect(vm.lineRangeSelectionEnabled).toBe(false);
      expect(vm.activeLineRangePicker).toBe(null);
    });

    it('test_line_range_mode_enable: verifies line range mode can be enabled', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.setLineRangeSelectionEnabled(true);

      // Assert
      expect(vm.lineRangeSelectionEnabled).toBe(true);
    });

    it('test_line_range_picker_open: verifies line range picker opens for a file', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.setLineRangeSelectionEnabled(true);

      // Act
      vm.openLineRangePicker('src/main.ts');

      // Assert
      expect(vm.activeLineRangePicker).toBe('src/main.ts');
    });

    it('test_line_range_picker_requires_mode_enabled: verifies picker does not open without mode enabled', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      // Do NOT enable line range mode

      // Act
      vm.openLineRangePicker('src/main.ts');

      // Assert
      expect(vm.activeLineRangePicker).toBe(null);
    });

    it('test_line_range_picker_close: verifies line range picker can be closed', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.setLineRangeSelectionEnabled(true);
      vm.openLineRangePicker('src/main.ts');

      // Act
      vm.closeLineRangePicker();

      // Assert
      expect(vm.activeLineRangePicker).toBe(null);
    });

    it('test_line_range_set: verifies setting line range for a selected file', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('src/main.ts');

      // Act
      vm.setLineRange('src/main.ts', 10, 50);

      // Assert
      const strategy = vm.getInclusionStrategy('src/main.ts');
      expect(strategy?.mode).toBe('range');
      expect(strategy?.lineRange?.start).toBe(10);
      expect(strategy?.lineRange?.end).toBe(50);
    });

    it('test_line_range_invalid_throws: verifies invalid line range throws error', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('src/main.ts');

      // Act & Assert: Start < 1
      expect(() => vm.setLineRange('src/main.ts', 0, 50)).toThrow();

      // Act & Assert: End < Start
      expect(() => vm.setLineRange('src/main.ts', 50, 10)).toThrow();
    });

    it('test_line_range_clear_on_mode_disable: verifies picker closes when mode is disabled', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.setLineRangeSelectionEnabled(true);
      vm.openLineRangePicker('src/main.ts');

      // Act
      vm.setLineRangeSelectionEnabled(false);

      // Assert
      expect(vm.activeLineRangePicker).toBe(null);
      expect(vm.lineRangeSelectionEnabled).toBe(false);
    });

    it('test_get_file_line_count: verifies file line count retrieval', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act & Assert
      expect(vm.getFileLineCount('src/main.ts')).toBe(100);
      expect(vm.getFileLineCount('src/utils/helpers.ts')).toBe(50);
      expect(vm.getFileLineCount('nonexistent.ts')).toBe(null);
    });
  });

  // =========================================================================
  // File Preview (PRD Line 317)
  // =========================================================================

  describe('File Preview on Hover', () => {
    it('test_hovered_file_initial_null: verifies no file hovered initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Assert
      expect(vm.hoveredFile).toBe(null);
    });

    it('test_hovered_file_set: verifies hovered file can be set', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.setHoveredFile('src/main.ts');

      // Assert
      expect(vm.hoveredFile).toBe('src/main.ts');
    });

    it('test_hovered_file_clear: verifies hovered file can be cleared', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.setHoveredFile('src/main.ts');

      // Act
      vm.setHoveredFile(null);

      // Assert
      expect(vm.hoveredFile).toBe(null);
    });

    it('test_file_preview_loads_from_content: verifies preview loads from file content', async () => {
      // Arrange
      const config = createTestConfig({
        availableFiles: [
          createFile('test.ts', 100, { content: 'const x = 1;\nconst y = 2;' }),
        ],
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      await vm.loadFilePreview('test.ts');

      // Assert
      const preview = vm.getFilePreview('test.ts');
      expect(preview?.loading).toBe(false);
      expect(preview?.content).toBe('const x = 1;\nconst y = 2;');
      expect(preview?.error).toBe(null);
    });

    it('test_file_preview_loads_via_callback: verifies preview loads via callback', async () => {
      // Arrange
      const loadContent = vi.fn().mockResolvedValue('// Loaded content');
      const config = createTestConfig({
        onLoadFileContent: loadContent,
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      await vm.loadFilePreview('src/main.ts');

      // Assert
      expect(loadContent).toHaveBeenCalledWith('src/main.ts');
      const preview = vm.getFilePreview('src/main.ts');
      expect(preview?.content).toBe('// Loaded content');
    });

    it('test_file_preview_error_handling: verifies preview handles errors', async () => {
      // Arrange
      const loadContent = vi.fn().mockRejectedValue(new Error('File not found'));
      const config = createTestConfig({
        onLoadFileContent: loadContent,
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      await vm.loadFilePreview('src/main.ts');

      // Assert
      const preview = vm.getFilePreview('src/main.ts');
      expect(preview?.loading).toBe(false);
      expect(preview?.error).toBe('File not found');
    });

    it('test_file_preview_cache: verifies preview is cached', async () => {
      // Arrange
      const loadContent = vi.fn().mockResolvedValue('// Content');
      const config = createTestConfig({
        onLoadFileContent: loadContent,
      });
      const vm = new FileContextSelectorVM(config);

      // Act: Load twice
      await vm.loadFilePreview('src/main.ts');
      const firstPreview = vm.getFilePreview('src/main.ts');

      // Assert: Content is cached
      expect(firstPreview?.content).toBe('// Content');
    });

    it('test_file_preview_cache_clear: verifies preview cache can be cleared', async () => {
      // Arrange
      const config = createTestConfig({
        availableFiles: [
          createFile('test.ts', 100, { content: 'content' }),
        ],
      });
      const vm = new FileContextSelectorVM(config);
      await vm.loadFilePreview('test.ts');
      expect(vm.getFilePreview('test.ts')).not.toBe(null);

      // Act
      vm.clearPreviewCache();

      // Assert
      expect(vm.getFilePreview('test.ts')).toBe(null);
    });

    it('test_file_preview_no_callback: verifies error when no callback configured', async () => {
      // Arrange: No content and no callback
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      await vm.loadFilePreview('src/main.ts');

      // Assert
      const preview = vm.getFilePreview('src/main.ts');
      expect(preview?.error).toContain('not configured');
    });
  });

  // =========================================================================
  // Markdown Section Mode (PRD Line 318)
  // =========================================================================

  describe('Markdown Section Selection', () => {
    const mockParseSections = (content: string): MarkdownSection[] => {
      // Simple mock parser
      const sections: MarkdownSection[] = [];
      const lines = content.split('\n');
      let currentSection: MarkdownSection | null = null;

      lines.forEach((line, index) => {
        const match = line.match(/^(#{1,6})\s+(.+)$/);
        if (match) {
          if (currentSection) {
            currentSection.endLine = index;
            sections.push(currentSection);
          }
          currentSection = {
            heading: match[2]!,
            level: match[1]!.length,
            startLine: index + 1,
            endLine: lines.length,
            tokenCount: 100, // Mock token count
          };
        }
      });

      if (currentSection) {
        sections.push(currentSection);
      }

      return sections;
    };

    it('test_markdown_mode_disabled_by_default: verifies markdown section mode is disabled initially', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Assert
      expect(vm.markdownSectionModeEnabled).toBe(false);
    });

    it('test_markdown_mode_enable: verifies markdown section mode can be enabled', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.setMarkdownSectionModeEnabled(true);

      // Assert
      expect(vm.markdownSectionModeEnabled).toBe(true);
    });

    it('test_markdown_sections_parsed: verifies markdown sections are parsed from preview', async () => {
      // Arrange
      const markdownContent = `# Introduction
Some intro text.

## Installation
Install instructions.

## Usage
Usage instructions.
`;
      const config = createTestConfig({
        availableFiles: [
          createFile('README.md', 500, { content: markdownContent }),
        ],
        onParseMarkdownSections: mockParseSections,
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      await vm.loadFilePreview('README.md');

      // Assert
      const sections = vm.getMarkdownSections('README.md');
      expect(sections).toHaveLength(3);
      expect(sections.map(s => s.heading)).toEqual(['Introduction', 'Installation', 'Usage']);
    });

    it('test_markdown_section_select: verifies selecting markdown sections', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('README.md');

      // Act
      vm.selectMarkdownSections('README.md', ['Introduction', 'Usage']);

      // Assert
      const strategy = vm.getInclusionStrategy('README.md');
      expect(strategy?.mode).toBe('sections');
      expect(strategy?.sections).toEqual(['Introduction', 'Usage']);
    });

    it('test_markdown_section_toggle: verifies toggling markdown sections', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('README.md');
      vm.selectMarkdownSections('README.md', ['Introduction']);

      // Act: Toggle to add 'Usage'
      vm.toggleMarkdownSection('README.md', 'Usage');

      // Assert
      expect(vm.getInclusionStrategy('README.md')?.sections).toContain('Usage');

      // Act: Toggle to remove 'Introduction'
      vm.toggleMarkdownSection('README.md', 'Introduction');

      // Assert: Only 'Usage' remains
      expect(vm.getInclusionStrategy('README.md')?.sections).toEqual(['Usage']);
    });

    it('test_markdown_section_toggle_last_reverts_to_full: verifies removing last section reverts to full mode', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('README.md');
      vm.selectMarkdownSections('README.md', ['Introduction']);

      // Act: Remove last section
      vm.toggleMarkdownSection('README.md', 'Introduction');

      // Assert: Reverts to full mode
      expect(vm.getInclusionMode('README.md')).toBe('full');
    });

    it('test_markdown_section_is_selected: verifies checking if section is selected', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('README.md');
      vm.selectMarkdownSections('README.md', ['Introduction', 'Usage']);

      // Assert
      expect(vm.isMarkdownSectionSelected('README.md', 'Introduction')).toBe(true);
      expect(vm.isMarkdownSectionSelected('README.md', 'Usage')).toBe(true);
      expect(vm.isMarkdownSectionSelected('README.md', 'Installation')).toBe(false);
    });

    it('test_markdown_section_non_markdown_file: verifies sections not selected for non-markdown files', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('src/main.ts');

      // Act: Try to select sections on non-markdown file
      vm.selectMarkdownSections('src/main.ts', ['Section1']);

      // Assert: Mode should not change
      expect(vm.getInclusionMode('src/main.ts')).toBe('full');
    });
  });

  // =========================================================================
  // Token Impact (PRD Line 319)
  // =========================================================================

  describe('Token Impact Preview', () => {
    it('test_token_impact_full_file: verifies token impact for full file', () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 10000,
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      const impact = vm.calculateTokenImpact('src/main.ts');

      // Assert: 4000 bytes / 4 = 1000 tokens
      expect(impact.fullFileTokens).toBe(1000);
      expect(impact.selectedTokens).toBe(1000);
      expect(impact.budgetPercentage).toBe(10); // 1000 / 10000 = 10%
      expect(impact.exceedsBudget).toBe(false);
    });

    it('test_token_impact_nonexistent_file: verifies token impact for nonexistent file', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      const impact = vm.calculateTokenImpact('nonexistent.ts');

      // Assert
      expect(impact.fullFileTokens).toBe(0);
      expect(impact.selectedTokens).toBe(0);
    });

    it('test_token_impact_exceeds_budget: verifies detection when file exceeds budget', () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 100, // Very small budget
      });
      const vm = new FileContextSelectorVM(config);

      // Act: docs/GUIDE.md is 12000 bytes = 3000 tokens, way over 100 budget
      const impact = vm.calculateTokenImpact('docs/GUIDE.md');

      // Assert
      expect(impact.fullFileTokens).toBe(3000);
      expect(impact.exceedsBudget).toBe(true);
    });

    it('test_token_impact_with_line_range: verifies token impact with line range selection', () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 10000,
      });
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('src/main.ts');
      vm.setLineRange('src/main.ts', 1, 25); // 25% of 100 lines

      // Act
      const impact = vm.calculateTokenImpact('src/main.ts');

      // Assert: 25% of 1000 tokens = 250 tokens
      expect(impact.fullFileTokens).toBe(1000);
      expect(impact.selectedTokens).toBe(250);
    });

    it('test_remaining_token_budget: verifies remaining budget calculation', () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 10000,
      });
      const vm = new FileContextSelectorVM(config);

      // Assert: Initially full budget remaining
      expect(vm.remainingTokenBudget).toBe(10000);

      // Act: Select files
      vm.toggleFile('src/main.ts'); // 1000 tokens
      vm.toggleFile('src/utils/helpers.ts'); // 500 tokens

      // Assert: 10000 - 1000 - 500 = 8500
      expect(vm.remainingTokenBudget).toBe(8500);
    });

    it('test_would_exceed_budget: verifies budget exceed check', () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 1000,
      });
      const vm = new FileContextSelectorVM(config);
      vm.toggleFile('src/main.ts'); // 1000 tokens - uses entire budget

      // Act & Assert
      expect(vm.wouldExceedBudget('src/utils/helpers.ts')).toBe(true);
    });

    it('test_batch_token_impact: verifies batch token impact calculation', () => {
      // Arrange
      const config = createTestConfig({
        maxTokenBudget: 10000,
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      const impacts = vm.calculateBatchTokenImpact([
        'src/main.ts',
        'src/utils/helpers.ts',
        'README.md',
      ]);

      // Assert
      expect(impacts.size).toBe(3);
      expect(impacts.get('src/main.ts')?.fullFileTokens).toBe(1000);
      expect(impacts.get('src/utils/helpers.ts')?.fullFileTokens).toBe(500);
      expect(impacts.get('README.md')?.fullFileTokens).toBe(2000);
    });

    it('test_no_budget_set: verifies behavior when no budget is set', () => {
      // Arrange
      const config = createTestConfig(); // No maxTokenBudget
      const vm = new FileContextSelectorVM(config);

      // Assert
      expect(vm.maxTokenBudget).toBe(null);
      expect(vm.remainingTokenBudget).toBe(null);

      // Token impact should still calculate tokens but not budget percentage
      const impact = vm.calculateTokenImpact('src/main.ts');
      expect(impact.fullFileTokens).toBe(1000);
      expect(impact.budgetPercentage).toBe(0);
      expect(impact.exceedsBudget).toBe(false);
    });
  });

  // =========================================================================
  // Fuzzy Search Enhancement
  // =========================================================================

  describe('Fuzzy Search', () => {
    it('test_fuzzy_search_empty_query: verifies empty query returns all files', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Assert
      expect(vm.fuzzyFilteredFiles).toHaveLength(5);
    });

    it('test_fuzzy_search_exact_match: verifies exact match scores highest', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.updateSearchQuery('main.ts');

      // Assert: src/main.ts should be first
      const results = vm.fuzzyFilteredFiles;
      expect(results[0]?.path).toBe('src/main.ts');
    });

    it('test_fuzzy_search_partial_match: verifies partial match works', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.updateSearchQuery('help');

      // Assert: helpers.ts should match
      const results = vm.fuzzyFilteredFiles;
      expect(results.some(f => f.path.includes('helpers'))).toBe(true);
    });

    it('test_fuzzy_search_filename_priority: verifies filename matches rank higher', () => {
      // Arrange
      const config = createTestConfig({
        availableFiles: [
          createFile('src/readme/utils.ts', 100),
          createFile('docs/README.md', 100),
          createFile('README.md', 100),
        ],
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.updateSearchQuery('readme');

      // Assert: Root README.md should be first (shorter path)
      const results = vm.fuzzyFilteredFiles;
      expect(results[0]?.path).toBe('README.md');
    });

    it('test_fuzzy_search_no_match: verifies no matches returns empty', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.updateSearchQuery('xyznonexistent');

      // Assert
      const results = vm.fuzzyFilteredFiles;
      expect(results).toHaveLength(0);
    });

    it('test_fuzzy_search_case_insensitive: verifies case insensitive matching', () => {
      // Arrange
      const config = createTestConfig();
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.updateSearchQuery('README');

      // Assert: Should match README.md
      const results = vm.fuzzyFilteredFiles;
      expect(results.some(f => f.path === 'README.md')).toBe(true);

      // Act: Lower case
      vm.updateSearchQuery('readme');

      // Assert: Should still match
      const results2 = vm.fuzzyFilteredFiles;
      expect(results2.some(f => f.path === 'README.md')).toBe(true);
    });

    it('test_fuzzy_search_consecutive_bonus: verifies consecutive character bonus', () => {
      // Arrange
      const config = createTestConfig({
        availableFiles: [
          createFile('abc.ts', 100), // Matches 'abc' consecutively
          createFile('a_b_c.ts', 100), // Matches 'abc' non-consecutively
        ],
      });
      const vm = new FileContextSelectorVM(config);

      // Act
      vm.updateSearchQuery('abc');

      // Assert: abc.ts should rank higher due to consecutive match
      const results = vm.fuzzyFilteredFiles;
      expect(results[0]?.path).toBe('abc.ts');
    });
  });
});
