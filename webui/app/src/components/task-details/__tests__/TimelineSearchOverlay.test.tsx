/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: TimelineSearchOverlay Component Tests
 *
 * Comprehensive test suite for the TimelineSearchOverlay component covering:
 * - Search input functionality
 * - Match count display
 * - Navigation buttons (previous/next)
 * - Search options (case sensitive, whole word, regex)
 * - Keyboard shortcuts
 * - Open/close behavior
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { TimelineSearchOverlay } from '../TimelineSearchOverlay';

describe('M0.6: TimelineSearchOverlay Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders when isOpen is true', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const overlay = screen.getByTestId('timeline-search-overlay');
      expect(overlay).toBeTruthy();
    });

    it('does not render when isOpen is false', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={false}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const overlay = screen.queryByTestId('timeline-search-overlay');
      expect(overlay).toBeFalsy();
    });

    it('renders search input', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const input = screen.getByTestId('search-input');
      expect(input).toBeTruthy();
    });

    it('renders with initial query', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          initialQuery="test query"
        />
      ));

      const input = screen.getByTestId('search-input') as HTMLInputElement;
      expect(input.value).toBe('test query');
    });
  });

  describe('Search Input', () => {
    it('calls onSearch when input changes', async () => {
      const onSearch = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={onSearch}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const input = screen.getByTestId('search-input');
      await fireEvent.input(input, { target: { value: 'hello' } });

      expect(onSearch).toHaveBeenCalledWith('hello', expect.any(Object));
    });

    it('passes search options to onSearch', async () => {
      const onSearch = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={onSearch}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const input = screen.getByTestId('search-input');
      await fireEvent.input(input, { target: { value: 'test' } });

      expect(onSearch).toHaveBeenCalledWith('test', {
        caseSensitive: false,
        wholeWord: false,
        regex: false,
      });
    });
  });

  describe('Match Count Display', () => {
    it('shows "Type to search" when query is empty', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const matchCount = screen.getByTestId('match-count');
      expect(matchCount.textContent).toBe('Type to search');
    });

    it('shows "No matches" when no matches found', async () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          initialQuery="test"
        />
      ));

      const matchCount = screen.getByTestId('match-count');
      expect(matchCount.textContent).toBe('No matches');
    });

    it('shows "1 match" for single match', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={1}
          currentMatch={1}
          initialQuery="test"
        />
      ));

      const matchCount = screen.getByTestId('match-count');
      expect(matchCount.textContent).toBe('1 match');
    });

    it('shows "X of Y matches" for multiple matches', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={12}
          currentMatch={3}
          initialQuery="test"
        />
      ));

      const matchCount = screen.getByTestId('match-count');
      expect(matchCount.textContent).toBe('3 of 12 matches');
    });

    it('shows "Searching..." when isSearching is true', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          isSearching={true}
        />
      ));

      const matchCount = screen.getByTestId('match-count');
      expect(matchCount.textContent).toBe('Searching...');
    });

    it('shows error message when error is provided', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          error="Invalid regex"
        />
      ));

      const matchCount = screen.getByTestId('match-count');
      expect(matchCount.textContent).toBe('Invalid regex');
    });
  });

  describe('Navigation Buttons', () => {
    it('renders previous and next buttons', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const previousButton = screen.getByTestId('previous-button');
      const nextButton = screen.getByTestId('next-button');

      expect(previousButton).toBeTruthy();
      expect(nextButton).toBeTruthy();
    });

    it('calls onPrevious when previous button clicked', async () => {
      const onPrevious = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={onPrevious}
          matchCount={5}
          currentMatch={2}
        />
      ));

      const previousButton = screen.getByTestId('previous-button');
      await fireEvent.click(previousButton);

      expect(onPrevious).toHaveBeenCalledTimes(1);
    });

    it('calls onNext when next button clicked', async () => {
      const onNext = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={onNext}
          onPrevious={() => {}}
          matchCount={5}
          currentMatch={2}
        />
      ));

      const nextButton = screen.getByTestId('next-button');
      await fireEvent.click(nextButton);

      expect(onNext).toHaveBeenCalledTimes(1);
    });

    it('disables navigation buttons when no matches', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const previousButton = screen.getByTestId('previous-button');
      const nextButton = screen.getByTestId('next-button');

      expect(previousButton.hasAttribute('disabled')).toBe(true);
      expect(nextButton.hasAttribute('disabled')).toBe(true);
    });

    it('enables navigation buttons when matches exist', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const previousButton = screen.getByTestId('previous-button');
      const nextButton = screen.getByTestId('next-button');

      expect(previousButton.hasAttribute('disabled')).toBe(false);
      expect(nextButton.hasAttribute('disabled')).toBe(false);
    });
  });

  describe('Search Options', () => {
    it('renders case sensitive toggle', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const toggle = screen.getByTestId('case-sensitive-toggle');
      expect(toggle).toBeTruthy();
      expect(toggle.textContent).toBe('Aa');
    });

    it('renders whole word toggle', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const toggle = screen.getByTestId('whole-word-toggle');
      expect(toggle).toBeTruthy();
    });

    it('renders regex toggle', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const toggle = screen.getByTestId('regex-toggle');
      expect(toggle).toBeTruthy();
      expect(toggle.textContent).toBe('.*');
    });

    it('toggles case sensitive option when clicked', async () => {
      const onSearch = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={onSearch}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          initialQuery="test"
        />
      ));

      const toggle = screen.getByTestId('case-sensitive-toggle');
      await fireEvent.click(toggle);

      // Find the call after the toggle click
      const calls = onSearch.mock.calls;
      const lastCall = calls[calls.length - 1];
      expect(lastCall).toBeDefined();
      expect(lastCall![1].caseSensitive).toBe(true);
    });

    it('toggles whole word option when clicked', async () => {
      const onSearch = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={onSearch}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          initialQuery="test"
        />
      ));

      const toggle = screen.getByTestId('whole-word-toggle');
      await fireEvent.click(toggle);

      const calls = onSearch.mock.calls;
      const lastCall = calls[calls.length - 1];
      expect(lastCall).toBeDefined();
      expect(lastCall![1].wholeWord).toBe(true);
    });

    it('toggles regex option when clicked', async () => {
      const onSearch = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={onSearch}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          initialQuery="test"
        />
      ));

      const toggle = screen.getByTestId('regex-toggle');
      await fireEvent.click(toggle);

      const calls = onSearch.mock.calls;
      const lastCall = calls[calls.length - 1];
      expect(lastCall).toBeDefined();
      expect(lastCall![1].regex).toBe(true);
    });

    it('applies active styling to toggled options', async () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
          initialOptions={{ caseSensitive: true }}
        />
      ));

      const toggle = screen.getByTestId('case-sensitive-toggle');
      expect(toggle.getAttribute('aria-pressed')).toBe('true');
    });
  });

  describe('Close Button', () => {
    it('renders close button', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const closeButton = screen.getByTestId('close-button');
      expect(closeButton).toBeTruthy();
    });

    it('calls onClose when close button clicked', async () => {
      const onClose = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={onClose}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const closeButton = screen.getByTestId('close-button');
      await fireEvent.click(closeButton);

      expect(onClose).toHaveBeenCalledTimes(1);
    });
  });

  describe('Keyboard Shortcuts', () => {
    it('calls onClose on Escape key', async () => {
      const onClose = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={onClose}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const overlay = screen.getByTestId('timeline-search-overlay');
      await fireEvent.keyDown(overlay, { key: 'Escape' });

      expect(onClose).toHaveBeenCalledTimes(1);
    });

    it('calls onNext on Enter key', async () => {
      const onNext = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={onNext}
          onPrevious={() => {}}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const overlay = screen.getByTestId('timeline-search-overlay');
      await fireEvent.keyDown(overlay, { key: 'Enter' });

      expect(onNext).toHaveBeenCalledTimes(1);
    });

    it('calls onPrevious on Shift+Enter', async () => {
      const onPrevious = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={onPrevious}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const overlay = screen.getByTestId('timeline-search-overlay');
      await fireEvent.keyDown(overlay, { key: 'Enter', shiftKey: true });

      expect(onPrevious).toHaveBeenCalledTimes(1);
    });

    it('calls onNext on Ctrl+G', async () => {
      const onNext = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={onNext}
          onPrevious={() => {}}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const overlay = screen.getByTestId('timeline-search-overlay');
      await fireEvent.keyDown(overlay, { key: 'g', ctrlKey: true });

      expect(onNext).toHaveBeenCalledTimes(1);
    });

    it('calls onPrevious on Ctrl+Shift+G', async () => {
      const onPrevious = vi.fn();

      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={onPrevious}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const overlay = screen.getByTestId('timeline-search-overlay');
      await fireEvent.keyDown(overlay, { key: 'g', ctrlKey: true, shiftKey: true });

      expect(onPrevious).toHaveBeenCalledTimes(1);
    });
  });

  describe('Accessibility', () => {
    it('input has proper aria-label', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const input = screen.getByTestId('search-input');
      expect(input.getAttribute('aria-label')).toBe('Search timeline');
    });

    it('navigation buttons have proper aria-labels', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={5}
          currentMatch={1}
        />
      ));

      const previousButton = screen.getByTestId('previous-button');
      const nextButton = screen.getByTestId('next-button');

      expect(previousButton.getAttribute('aria-label')).toBe('Previous match');
      expect(nextButton.getAttribute('aria-label')).toBe('Next match');
    });

    it('option toggles have aria-pressed attribute', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const caseSensitive = screen.getByTestId('case-sensitive-toggle');
      const wholeWord = screen.getByTestId('whole-word-toggle');
      const regex = screen.getByTestId('regex-toggle');

      expect(caseSensitive.getAttribute('aria-pressed')).toBe('false');
      expect(wholeWord.getAttribute('aria-pressed')).toBe('false');
      expect(regex.getAttribute('aria-pressed')).toBe('false');
    });

    it('close button has proper aria-label', () => {
      render(() => (
        <TimelineSearchOverlay
          isOpen={true}
          onClose={() => {}}
          onSearch={() => {}}
          onNext={() => {}}
          onPrevious={() => {}}
          matchCount={0}
          currentMatch={0}
        />
      ));

      const closeButton = screen.getByTestId('close-button');
      expect(closeButton.getAttribute('aria-label')).toBe('Close search');
    });
  });

  describe('Event Propagation', () => {
    it('stops propagation on button clicks', async () => {
      const onParentClick = vi.fn();

      render(() => (
        <div onClick={onParentClick}>
          <TimelineSearchOverlay
            isOpen={true}
            onClose={() => {}}
            onSearch={() => {}}
            onNext={() => {}}
            onPrevious={() => {}}
            matchCount={5}
            currentMatch={1}
          />
        </div>
      ));

      const previousButton = screen.getByTestId('previous-button');
      await fireEvent.click(previousButton);

      const nextButton = screen.getByTestId('next-button');
      await fireEvent.click(nextButton);

      const closeButton = screen.getByTestId('close-button');
      await fireEvent.click(closeButton);

      expect(onParentClick).toHaveBeenCalledTimes(0);
    });
  });
});
