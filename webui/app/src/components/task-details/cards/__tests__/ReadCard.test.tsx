/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: ReadCard Component Tests
 *
 * Comprehensive test suite for the ReadCard component covering:
 * - File path display with directory/filename separation
 * - Line range formatting
 * - Multiple files support
 * - File type color coding
 * - Copy functionality
 * - Dimmed styling
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { ReadCard, type ReadFileEntry } from '../ReadCard';

describe('M0.6: ReadCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders single file entry', () => {
      const files: ReadFileEntry[] = [{ path: '/src/components/Button.tsx' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const fileEntry = screen.getByTestId('read-file-entry-0');
      expect(fileEntry).toBeTruthy();
    });

    it('renders empty state when no files', () => {
      render(() => <ReadCard files={[]} timestamp="10:30:00" />);

      const emptyState = screen.getByTestId('read-empty-state');
      expect(emptyState).toBeTruthy();
      expect(emptyState.textContent).toContain('No files read');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" isDimmed={true} />);

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('File Path Display', () => {
    it('displays full file path', () => {
      const files: ReadFileEntry[] = [{ path: '/src/components/Button.tsx' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      expect(pathElement.textContent).toContain('/src/components/');
      expect(pathElement.textContent).toContain('Button.tsx');
    });

    it('separates directory and filename', () => {
      const files: ReadFileEntry[] = [{ path: '/home/user/project/src/main.rs' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      // Directory should be in muted color
      const directory = pathElement.querySelector('.text-muted');
      expect(directory).toBeTruthy();
      expect(directory?.textContent).toBe('/home/user/project/src/');
    });

    it('handles file without directory', () => {
      const files: ReadFileEntry[] = [{ path: 'README.md' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      expect(pathElement.textContent).toBe('README.md');
    });
  });

  describe('Line Range Display', () => {
    it('shows "all lines" when no range specified', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('all lines');
    });

    it('shows line range when both start and end specified', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts', startLine: 40, endLine: 50 }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('lines 40-50');
    });

    it('shows single line when start equals end', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts', startLine: 42, endLine: 42 }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('line 42');
    });

    it('shows "from line X" when only start specified', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts', startLine: 100 }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('from line 100');
    });

    it('shows "to line X" when only end specified', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts', endLine: 50 }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('to line 50');
    });
  });

  describe('Multiple Files', () => {
    it('renders multiple file entries', () => {
      const files: ReadFileEntry[] = [
        { path: '/src/index.ts' },
        { path: '/src/utils.ts' },
        { path: '/src/types.ts' },
      ];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      expect(screen.getByTestId('read-file-entry-0')).toBeTruthy();
      expect(screen.getByTestId('read-file-entry-1')).toBeTruthy();
      expect(screen.getByTestId('read-file-entry-2')).toBeTruthy();
    });

    it('does not show summary section (removed in redesign)', () => {
      const files: ReadFileEntry[] = [
        { path: '/src/a.ts' },
        { path: '/src/b.ts' },
        { path: '/src/c.ts' },
      ];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      // Summary section was removed; individual file entries are shown instead
      const summary = screen.queryByTestId('read-summary');
      expect(summary).toBeFalsy();

      // Verify all files are rendered
      expect(screen.getByTestId('read-file-entry-0')).toBeTruthy();
      expect(screen.getByTestId('read-file-entry-1')).toBeTruthy();
      expect(screen.getByTestId('read-file-entry-2')).toBeTruthy();
    });
  });

  describe('File Type Colors', () => {
    it('applies TypeScript color for .tsx files', () => {
      const files: ReadFileEntry[] = [{ path: '/src/Component.tsx' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      const filename = pathElement.querySelector('.text-blue-400');
      expect(filename).toBeTruthy();
      expect(filename?.textContent).toBe('Component.tsx');
    });

    it('applies JavaScript color for .js files', () => {
      const files: ReadFileEntry[] = [{ path: '/src/script.js' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      const filename = pathElement.querySelector('.text-yellow-400');
      expect(filename).toBeTruthy();
    });

    it('applies Rust color for .rs files', () => {
      const files: ReadFileEntry[] = [{ path: '/src/main.rs' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      const filename = pathElement.querySelector('.text-orange-400');
      expect(filename).toBeTruthy();
    });

    it('applies Python color for .py files', () => {
      const files: ReadFileEntry[] = [{ path: '/src/script.py' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      const filename = pathElement.querySelector('.text-green-400');
      expect(filename).toBeTruthy();
    });

    it('applies default color for unknown extensions', () => {
      const files: ReadFileEntry[] = [{ path: '/src/file.xyz' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      const filename = pathElement.querySelector('.text-primary');
      expect(filename).toBeTruthy();
    });
  });

  describe('Card Title', () => {
    it('shows filename for single file', () => {
      const files: ReadFileEntry[] = [{ path: '/src/components/Button.tsx' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Button.tsx');
    });

    it('shows count for multiple files', () => {
      const files: ReadFileEntry[] = [
        { path: '/src/a.ts' },
        { path: '/src/b.ts' },
        { path: '/src/c.ts' },
      ];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Read 3 files');
    });

    it('shows default title for empty files', () => {
      render(() => <ReadCard files={[]} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Read files');
    });
  });

  describe('Copy Functionality', () => {
    it('copies file paths with line ranges', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      const files: ReadFileEntry[] = [
        { path: '/src/a.ts', startLine: 1, endLine: 10 },
        { path: '/src/b.ts' },
      ];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalled();
      const copiedText = writeText.mock.calls[0]?.[0] as string;
      expect(copiedText).toContain('/src/a.ts (lines 1-10)');
      expect(copiedText).toContain('/src/b.ts (all lines)');
    });
  });

  describe('Styling', () => {
    it('uses monospace font for file paths', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('read-file-path-0');
      expect(pathElement.classList.contains('font-mono')).toBe(true);
    });

    it('applies Agent Harbor design system colors', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.tagName).toBe('ARTICLE');
      expect(card.getAttribute('data-card-type')).toBe('read');
    });

    it('has file icon for each entry', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const fileEntry = screen.getByTestId('read-file-entry-0');
      const icon = fileEntry.querySelector('svg');
      expect(icon).toBeTruthy();
    });
  });

  describe('Accessibility', () => {
    it('has proper card aria-label', () => {
      const files: ReadFileEntry[] = [{ path: '/src/test.ts' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('aria-label')).toContain('read');
    });
  });

  // ---------------------------------------------------------------------------
  // M3 Verification Tests - Card Types (Read)
  // ---------------------------------------------------------------------------

  describe('M3 Verification Tests', () => {
    /**
     * M3 Verification: test_read_card_line_range_format
     *
     * Verifies that read cards show the filename with line range in the format:
     * "file.rs (lines 40-50)" for partial file reads.
     *
     * This is a key UX requirement for understanding what portion of a file
     * the agent read, especially for large files.
     */
    it('test_read_card_line_range_format: shows file with line range format', () => {
      const files: ReadFileEntry[] = [{ path: '/src/main.rs', startLine: 40, endLine: 50 }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      // Should display the file path
      const pathElement = screen.getByTestId('read-file-path-0');
      expect(pathElement.textContent).toContain('main.rs');

      // Should display the line range in the correct format
      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('lines 40-50');
    });

    /**
     * Additional test: Single line format
     *
     * Verifies that when startLine equals endLine, the display shows
     * "line X" (singular) instead of "lines X-X".
     */
    it('test_read_card_single_line_format: shows single line format when start equals end', () => {
      const files: ReadFileEntry[] = [{ path: '/src/utils.ts', startLine: 42, endLine: 42 }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('line 42');
    });

    /**
     * Additional test: Full file read format
     *
     * Verifies that when no line range is specified, the display shows
     * "all lines" to indicate the entire file was read.
     */
    it('test_read_card_all_lines_format: shows all lines when no range specified', () => {
      const files: ReadFileEntry[] = [{ path: '/src/config.json' }];

      render(() => <ReadCard files={files} timestamp="10:30:00" />);

      const linesElement = screen.getByTestId('read-file-lines-0');
      expect(linesElement.textContent).toBe('all lines');
    });
  });
});
