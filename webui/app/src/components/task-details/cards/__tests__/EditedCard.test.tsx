/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: EditedCard Component Tests
 *
 * Comprehensive test suite for the EditedCard component covering:
 * - File path display with directory/filename separation
 * - Diff statistics (+N -M) with colored display
 * - Inline diff preview with collapsible content
 * - Multiple files support with totals
 * - Copy functionality
 * - Dimmed styling
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { EditedCard, type EditedFileEntry } from '../EditedCard';

describe('M0.6: EditedCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders single file entry', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/components/Button.tsx', linesAdded: 10, linesRemoved: 5 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const fileEntry = screen.getByTestId('edited-file-entry-0');
      expect(fileEntry).toBeTruthy();
    });

    it('renders empty state when no files', () => {
      render(() => <EditedCard files={[]} timestamp="10:30:00" />);

      const emptyState = screen.getByTestId('edited-empty-state');
      expect(emptyState).toBeTruthy();
      expect(emptyState.textContent).toContain('No files edited');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" isDimmed={true} />);

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('Diff Statistics Display', () => {
    it('shows green +N for lines added', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 25, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const addedElement = screen.getByTestId('lines-added');
      expect(addedElement).toBeTruthy();
      expect(addedElement.textContent).toBe('+25');
      expect(addedElement.classList.contains('text-status-success')).toBe(true);
    });

    it('shows red -N for lines removed', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 0, linesRemoved: 15 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const removedElement = screen.getByTestId('lines-removed');
      expect(removedElement).toBeTruthy();
      expect(removedElement.textContent).toBe('-15');
      expect(removedElement.classList.contains('text-status-error')).toBe(true);
    });

    it('shows both additions and deletions', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 10, linesRemoved: 5 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      expect(screen.getByTestId('lines-added').textContent).toBe('+10');
      expect(screen.getByTestId('lines-removed').textContent).toBe('-5');
    });

    it('shows "(no changes)" when both are zero', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 0, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const noChanges = screen.getByTestId('no-changes');
      expect(noChanges).toBeTruthy();
      expect(noChanges.textContent).toBe('(no changes)');
    });
  });

  describe('File Path Display', () => {
    it('displays full file path', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/components/Button.tsx', linesAdded: 1, linesRemoved: 1 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('edited-file-path-0');
      expect(pathElement.textContent).toContain('/src/components/');
      expect(pathElement.textContent).toContain('Button.tsx');
    });

    it('separates directory and filename', () => {
      const files: EditedFileEntry[] = [
        { path: '/home/user/project/src/main.rs', linesAdded: 5, linesRemoved: 2 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('edited-file-path-0');
      const directory = pathElement.querySelector('.text-muted');
      expect(directory).toBeTruthy();
      expect(directory?.textContent).toBe('/home/user/project/src/');
    });

    it('applies file type color to filename', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/Component.tsx', linesAdded: 1, linesRemoved: 0 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('edited-file-path-0');
      const filename = pathElement.querySelector('.text-blue-400');
      expect(filename).toBeTruthy();
      expect(filename?.textContent).toBe('Component.tsx');
    });
  });

  describe('Multiple Files', () => {
    it('renders multiple file entries', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/a.ts', linesAdded: 5, linesRemoved: 2 },
        { path: '/src/b.ts', linesAdded: 10, linesRemoved: 3 },
        { path: '/src/c.ts', linesAdded: 2, linesRemoved: 8 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      expect(screen.getByTestId('edited-file-entry-0')).toBeTruthy();
      expect(screen.getByTestId('edited-file-entry-1')).toBeTruthy();
      expect(screen.getByTestId('edited-file-entry-2')).toBeTruthy();
    });

    it('shows total summary for multiple files', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/a.ts', linesAdded: 5, linesRemoved: 2 },
        { path: '/src/b.ts', linesAdded: 10, linesRemoved: 3 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const summary = screen.getByTestId('edited-total-summary');
      expect(summary).toBeTruthy();
      expect(summary.textContent).toContain('Total changes');
      // Total: +15 -5
      expect(summary.textContent).toContain('+15');
      expect(summary.textContent).toContain('-5');
    });

    it('does not show total summary for single file', () => {
      const files: EditedFileEntry[] = [{ path: '/src/single.ts', linesAdded: 5, linesRemoved: 2 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const summary = screen.queryByTestId('edited-total-summary');
      expect(summary).toBeFalsy();
    });
  });

  describe('Diff Preview', () => {
    it('shows diff preview when provided and expanded', async () => {
      const diffContent = `@@ -1,3 +1,4 @@
 existing line
+new line
-removed line
 another line`;

      const files: EditedFileEntry[] = [
        {
          path: '/src/test.ts',
          linesAdded: 1,
          linesRemoved: 1,
          diffPreview: diffContent,
        },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Diff preview should not be visible initially
      let diffPreview = screen.queryByTestId('diff-preview');
      expect(diffPreview).toBeFalsy();

      // Click to expand
      const fileEntry = screen.getByTestId('edited-file-entry-0');
      const header = fileEntry.firstElementChild;
      await fireEvent.click(header!);

      // Diff preview should now be visible
      diffPreview = screen.queryByTestId('diff-preview');
      expect(diffPreview).toBeTruthy();
    });

    it('highlights added lines in green', async () => {
      const diffContent = `+added line`;

      const files: EditedFileEntry[] = [
        {
          path: '/src/test.ts',
          linesAdded: 1,
          linesRemoved: 0,
          diffPreview: diffContent,
        },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Click to expand
      const fileEntry = screen.getByTestId('edited-file-entry-0');
      await fireEvent.click(fileEntry.firstElementChild!);

      const diffLine = screen.getByTestId('diff-line-0');
      expect(diffLine.classList.contains('bg-green-950/30')).toBe(true);
    });

    it('highlights removed lines in red', async () => {
      const diffContent = `-removed line`;

      const files: EditedFileEntry[] = [
        {
          path: '/src/test.ts',
          linesAdded: 0,
          linesRemoved: 1,
          diffPreview: diffContent,
        },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Click to expand
      const fileEntry = screen.getByTestId('edited-file-entry-0');
      await fireEvent.click(fileEntry.firstElementChild!);

      const diffLine = screen.getByTestId('diff-line-0');
      expect(diffLine.classList.contains('bg-red-950/30')).toBe(true);
    });

    it('highlights hunk headers in cyan', async () => {
      const diffContent = `@@ -1,3 +1,4 @@`;

      const files: EditedFileEntry[] = [
        {
          path: '/src/test.ts',
          linesAdded: 1,
          linesRemoved: 0,
          diffPreview: diffContent,
        },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Click to expand
      const fileEntry = screen.getByTestId('edited-file-entry-0');
      await fireEvent.click(fileEntry.firstElementChild!);

      const diffLine = screen.getByTestId('diff-line-0');
      const cyanText = diffLine.querySelector('.text-brand-primary');
      expect(cyanText).toBeTruthy();
    });

    it('toggles diff preview on click', async () => {
      const files: EditedFileEntry[] = [
        {
          path: '/src/test.ts',
          linesAdded: 1,
          linesRemoved: 0,
          diffPreview: '+added',
        },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const fileEntry = screen.getByTestId('edited-file-entry-0');
      const header = fileEntry.firstElementChild!;

      // Initially collapsed
      expect(screen.queryByTestId('diff-preview')).toBeFalsy();

      // Click to expand
      await fireEvent.click(header);
      expect(screen.queryByTestId('diff-preview')).toBeTruthy();

      // Click again to collapse
      await fireEvent.click(header);
      expect(screen.queryByTestId('diff-preview')).toBeFalsy();
    });

    it('does not make file entry clickable without diff preview', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const fileEntry = screen.getByTestId('edited-file-entry-0');
      const header = fileEntry.firstElementChild;
      // Without diff preview, should not have cursor-pointer class
      expect(header?.classList.contains('cursor-pointer')).toBe(false);
    });
  });

  describe('Card Title', () => {
    it('shows summary for single file', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/components/Button.tsx', linesAdded: 1, linesRemoved: 0 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Edited 1 file');
    });

    it('shows count for multiple files', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/a.ts', linesAdded: 1, linesRemoved: 0 },
        { path: '/src/b.ts', linesAdded: 2, linesRemoved: 1 },
        { path: '/src/c.ts', linesAdded: 0, linesRemoved: 3 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Edited 3 files');
    });

    it('shows default title for empty files', () => {
      render(() => <EditedCard files={[]} timestamp="10:30:00" />);

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Edited files');
    });
  });

  describe('Copy Functionality', () => {
    it('copies file paths with diff stats', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      const files: EditedFileEntry[] = [
        { path: '/src/a.ts', linesAdded: 10, linesRemoved: 5 },
        { path: '/src/b.ts', linesAdded: 3, linesRemoved: 0 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalled();
      const copiedText = writeText.mock.calls[0]?.[0] as string;
      expect(copiedText).toContain('/src/a.ts (+10 -5)');
      expect(copiedText).toContain('/src/b.ts (+3 -0)');
    });
  });

  describe('Styling', () => {
    it('uses monospace font for file paths', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const pathElement = screen.getByTestId('edited-file-path-0');
      expect(pathElement.classList.contains('font-mono')).toBe(true);
    });

    it('uses monospace font for diff stats', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 1 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const stats = screen.getByTestId('diff-stats');
      expect(stats.classList.contains('font-mono')).toBe(true);
    });

    it('applies Agent Harbor design system colors', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('bg-surface-overlay')).toBe(true);
    });

    it('has edit icon for each entry', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const fileEntry = screen.getByTestId('edited-file-entry-0');
      const icon = fileEntry.querySelector('svg');
      expect(icon).toBeTruthy();
    });
  });

  describe('Accessibility', () => {
    it('has proper card aria-label', () => {
      const files: EditedFileEntry[] = [{ path: '/src/test.ts', linesAdded: 1, linesRemoved: 0 }];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('aria-label')).toContain('edited');
    });
  });

  // ---------------------------------------------------------------------------
  // M3 Verification Tests - Card Types (Edited)
  // ---------------------------------------------------------------------------

  describe('M3 Verification Tests', () => {
    /**
     * M3 Verification: test_edited_card_diff_summary
     *
     * Verifies that edited cards show the diff summary in the format
     * "+N -M" with proper coloring:
     * - Green for additions (+N)
     * - Red for removals (-M)
     *
     * This is a key UX requirement for quickly understanding the scope
     * of file changes without expanding the full diff.
     */
    it('test_edited_card_diff_summary: shows diff summary with green/red coloring', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/component.tsx', linesAdded: 5, linesRemoved: 3 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Should have the diff stats element
      const diffStats = screen.getByTestId('diff-stats');
      expect(diffStats).toBeTruthy();

      // Should show additions in green
      const addedElement = screen.getByTestId('lines-added');
      expect(addedElement.textContent).toBe('+5');
      expect(addedElement.classList.contains('text-status-success')).toBe(true);

      // Should show removals in red
      const removedElement = screen.getByTestId('lines-removed');
      expect(removedElement.textContent).toBe('-3');
      expect(removedElement.classList.contains('text-status-error')).toBe(true);
    });

    /**
     * Additional test: Multiple files total summary
     *
     * Verifies that when multiple files are edited, the total changes
     * are displayed in a summary section.
     */
    it('test_edited_card_total_summary: shows total changes for multiple files', () => {
      const files: EditedFileEntry[] = [
        { path: '/src/a.ts', linesAdded: 10, linesRemoved: 2 },
        { path: '/src/b.ts', linesAdded: 5, linesRemoved: 3 },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Should have total summary section
      const totalSummary = screen.getByTestId('edited-total-summary');
      expect(totalSummary).toBeTruthy();
      expect(totalSummary.textContent).toContain('Total changes');
      // Total: +15 -5
      expect(totalSummary.textContent).toContain('+15');
      expect(totalSummary.textContent).toContain('-5');
    });

    /**
     * Additional test: Diff preview with line coloring
     *
     * Verifies that when diff preview is expanded, the diff lines
     * have proper background colors for added/removed lines.
     */
    it('test_edited_card_diff_preview_colors: shows diff preview with colored backgrounds', async () => {
      const diffContent = `@@ -1,3 +1,4 @@
 context line
+added line
-removed line
 another context`;

      const files: EditedFileEntry[] = [
        {
          path: '/src/test.ts',
          linesAdded: 1,
          linesRemoved: 1,
          diffPreview: diffContent,
        },
      ];

      render(() => <EditedCard files={files} timestamp="10:30:00" />);

      // Click to expand the diff preview
      const fileEntry = screen.getByTestId('edited-file-entry-0');
      const header = fileEntry.firstElementChild;
      await fireEvent.click(header!);

      // Diff preview should be visible
      const diffPreview = screen.getByTestId('diff-preview');
      expect(diffPreview).toBeTruthy();

      // Check diff line coloring
      // Line 0: @@ header - should have cyan text
      const hunkLine = screen.getByTestId('diff-line-0');
      expect(hunkLine.querySelector('.text-brand-primary')).toBeTruthy();

      // Line 2: +added line - should have green background
      const addedLine = screen.getByTestId('diff-line-2');
      expect(addedLine.classList.contains('bg-green-950/30')).toBe(true);

      // Line 3: -removed line - should have red background
      const removedLine = screen.getByTestId('diff-line-3');
      expect(removedLine.classList.contains('bg-red-950/30')).toBe(true);
    });
  });
});
