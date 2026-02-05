/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: DeletedCard Component Tests
 *
 * Comprehensive test suite for the DeletedCard component covering:
 * - File path display with strikethrough styling
 * - Trash icon display
 * - Warning banner
 * - Multiple files support
 * - Copy functionality
 * - Dimmed styling
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { DeletedCard } from '../DeletedCard';

describe('M0.6: DeletedCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders single file entry', () => {
      render(() => (
        <DeletedCard
          files={['/src/components/OldButton.tsx']}
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      const fileEntry = screen.getByTestId('deleted-file-entry-0');
      expect(fileEntry).toBeTruthy();
    });

    it('renders empty state when no files', () => {
      render(() => (
        <DeletedCard
          files={[]}
          timestamp="10:30:00"
        />
      ));

      const emptyState = screen.getByTestId('deleted-empty-state');
      expect(emptyState).toBeTruthy();
      expect(emptyState.textContent).toContain('No files deleted');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
          isDimmed={true}
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('File Path Display', () => {
    it('displays full file path with strikethrough', () => {
      render(() => (
        <DeletedCard
          files={['/src/components/Button.tsx']}
          timestamp="10:30:00"
        />
      ));

      const pathElement = screen.getByTestId('deleted-file-path-0');
      expect(pathElement.textContent).toContain('/src/components/');
      expect(pathElement.textContent).toContain('Button.tsx');
    });

    it('applies strikethrough to filename', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const pathElement = screen.getByTestId('deleted-file-path-0');
      const filename = pathElement.querySelector('.line-through.text-red-400');
      expect(filename).toBeTruthy();
      expect(filename?.textContent).toBe('test.ts');
    });

    it('applies strikethrough to directory', () => {
      render(() => (
        <DeletedCard
          files={['/home/user/project/src/file.ts']}
          timestamp="10:30:00"
        />
      ));

      const pathElement = screen.getByTestId('deleted-file-path-0');
      const directory = pathElement.querySelector('.line-through.text-gray-500');
      expect(directory).toBeTruthy();
      expect(directory?.textContent).toBe('/home/user/project/src/');
    });

    it('handles file without directory', () => {
      render(() => (
        <DeletedCard
          files={['README.md']}
          timestamp="10:30:00"
        />
      ));

      const pathElement = screen.getByTestId('deleted-file-path-0');
      expect(pathElement.textContent).toBe('README.md');
    });

    it('shows "Deleted" confirmation under each file', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const fileEntry = screen.getByTestId('deleted-file-entry-0');
      expect(fileEntry.textContent).toContain('Deleted');
    });
  });

  describe('Warning Banner', () => {
    it('shows warning banner for single file', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const banner = screen.getByTestId('deleted-warning-banner');
      expect(banner).toBeTruthy();
      expect(banner.textContent).toContain('This file has been deleted');
    });

    it('shows warning banner with count for multiple files', () => {
      render(() => (
        <DeletedCard
          files={['/src/a.ts', '/src/b.ts', '/src/c.ts']}
          timestamp="10:30:00"
        />
      ));

      const banner = screen.getByTestId('deleted-warning-banner');
      expect(banner).toBeTruthy();
      expect(banner.textContent).toContain('3 files have been deleted');
    });

    it('does not show warning banner when no files', () => {
      render(() => (
        <DeletedCard
          files={[]}
          timestamp="10:30:00"
        />
      ));

      const banner = screen.queryByTestId('deleted-warning-banner');
      expect(banner).toBeFalsy();
    });

    it('has warning icon in banner', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const banner = screen.getByTestId('deleted-warning-banner');
      const icon = banner.querySelector('svg');
      expect(icon).toBeTruthy();
    });
  });

  describe('Multiple Files', () => {
    it('renders multiple file entries', () => {
      render(() => (
        <DeletedCard
          files={['/src/a.ts', '/src/b.ts', '/src/c.ts']}
          timestamp="10:30:00"
        />
      ));

      expect(screen.getByTestId('deleted-file-entry-0')).toBeTruthy();
      expect(screen.getByTestId('deleted-file-entry-1')).toBeTruthy();
      expect(screen.getByTestId('deleted-file-entry-2')).toBeTruthy();
    });

    it('shows file count summary for multiple files', () => {
      render(() => (
        <DeletedCard
          files={['/src/a.ts', '/src/b.ts', '/src/c.ts']}
          timestamp="10:30:00"
        />
      ));

      const summary = screen.getByTestId('deleted-summary');
      expect(summary).toBeTruthy();
      expect(summary.textContent).toContain('3 files removed');
    });

    it('does not show summary for single file', () => {
      render(() => (
        <DeletedCard
          files={['/src/single.ts']}
          timestamp="10:30:00"
        />
      ));

      const summary = screen.queryByTestId('deleted-summary');
      expect(summary).toBeFalsy();
    });
  });

  describe('Trash Icon', () => {
    it('has trash icon for each entry', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const fileEntry = screen.getByTestId('deleted-file-entry-0');
      const icon = fileEntry.querySelector('svg');
      expect(icon).toBeTruthy();
    });

    it('trash icon has red color', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const fileEntry = screen.getByTestId('deleted-file-entry-0');
      const iconContainer = fileEntry.querySelector('.text-red-400');
      expect(iconContainer).toBeTruthy();
    });
  });

  describe('Card Title', () => {
    it('shows filename for single file', () => {
      render(() => (
        <DeletedCard
          files={['/src/components/Button.tsx']}
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Button.tsx');
    });

    it('shows count for multiple files', () => {
      render(() => (
        <DeletedCard
          files={['/src/a.ts', '/src/b.ts', '/src/c.ts']}
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Deleted 3 files');
    });

    it('shows default title for empty files', () => {
      render(() => (
        <DeletedCard
          files={[]}
          timestamp="10:30:00"
        />
      ));

      const title = screen.getByTestId('card-title');
      expect(title.textContent).toBe('Deleted files');
    });
  });

  describe('Copy Functionality', () => {
    it('copies all file paths', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      render(() => (
        <DeletedCard
          files={['/src/a.ts', '/src/b.ts', '/src/c.ts']}
          timestamp="10:30:00"
        />
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalled();
      const copiedText = writeText.mock.calls[0]?.[0] as string;
      expect(copiedText).toContain('/src/a.ts');
      expect(copiedText).toContain('/src/b.ts');
      expect(copiedText).toContain('/src/c.ts');
    });

    it('copies paths separated by newlines', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      render(() => (
        <DeletedCard
          files={['/src/a.ts', '/src/b.ts']}
          timestamp="10:30:00"
        />
      ));

      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalledWith('/src/a.ts\n/src/b.ts');
    });
  });

  describe('Styling', () => {
    it('uses monospace font for file paths', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const pathElement = screen.getByTestId('deleted-file-path-0');
      expect(pathElement.classList.contains('font-mono')).toBe(true);
    });

    it('applies red color scheme for deletion', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const fileEntry = screen.getByTestId('deleted-file-entry-0');
      // Should have red-tinted background
      expect(fileEntry.classList.contains('bg-red-950/20')).toBe(true);
    });

    it('applies Agent Harbor design system colors', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('bg-gray-900')).toBe(true);
    });
  });

  describe('Accessibility', () => {
    it('has proper card aria-label', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const card = screen.getByTestId('activity-card');
      expect(card.getAttribute('aria-label')).toContain('deleted');
    });

    it('icons are hidden from screen readers', () => {
      render(() => (
        <DeletedCard
          files={['/src/test.ts']}
          timestamp="10:30:00"
        />
      ));

      const fileEntry = screen.getByTestId('deleted-file-entry-0');
      const iconContainer = fileEntry.querySelector('[aria-hidden="true"]');
      expect(iconContainer).toBeTruthy();
    });
  });
});
