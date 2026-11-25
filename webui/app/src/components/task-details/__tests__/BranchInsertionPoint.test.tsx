/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M14: BranchInsertionPoint Component Tests
 *
 * Comprehensive test suite for the BranchInsertionPoint component covering:
 * - Visibility on hover
 * - Click behavior
 * - Disabled state
 * - Keyboard accessibility
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import { BranchInsertionPoint } from '@agent-harbor/webui-shared/components/task-details/BranchInsertionPoint';

describe('M14: BranchInsertionPoint Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders the branch insertion point container', () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} />);

      const container = screen.getByTestId('branch-insertion-point');
      expect(container).toBeTruthy();
    });

    it('sets position data attribute', () => {
      render(() => <BranchInsertionPoint position={5} onBranch={() => {}} />);

      const container = screen.getByTestId('branch-insertion-point');
      expect(container.getAttribute('data-position')).toBe('5');
    });

    it('hides indicator by default', () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} />);

      const button = screen.queryByTestId('branch-insertion-button');
      expect(button).toBeFalsy();
    });
  });

  describe('Hover Behavior', () => {
    it('shows indicator on mouse enter', async () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} />);

      const container = screen.getByTestId('branch-insertion-point');
      await fireEvent.mouseEnter(container);

      await waitFor(() => {
        const button = screen.getByTestId('branch-insertion-button');
        expect(button).toBeTruthy();
      });
    });

    it('hides indicator on mouse leave', async () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} />);

      const container = screen.getByTestId('branch-insertion-point');
      await fireEvent.mouseEnter(container);

      await waitFor(() => {
        expect(screen.getByTestId('branch-insertion-button')).toBeTruthy();
      });

      await fireEvent.mouseLeave(container);

      await waitFor(() => {
        expect(screen.queryByTestId('branch-insertion-button')).toBeFalsy();
      });
    });

    it('shows indicator when alwaysVisible is true', () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} alwaysVisible />);

      const button = screen.getByTestId('branch-insertion-button');
      expect(button).toBeTruthy();
    });
  });

  describe('Click Behavior', () => {
    it('calls onBranch with position when clicked', async () => {
      const onBranch = vi.fn();

      render(() => <BranchInsertionPoint position={3} onBranch={onBranch} alwaysVisible />);

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.click(button);

      expect(onBranch).toHaveBeenCalledTimes(1);
      expect(onBranch).toHaveBeenCalledWith(3);
    });

    it('does not call onBranch when disabled', async () => {
      const onBranch = vi.fn();

      render(() => (
        <BranchInsertionPoint position={0} onBranch={onBranch} disabled alwaysVisible />
      ));

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.click(button);

      expect(onBranch).not.toHaveBeenCalled();
    });
  });

  describe('Disabled State', () => {
    it('does not show indicator on hover when disabled', async () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} disabled />);

      const container = screen.getByTestId('branch-insertion-point');
      await fireEvent.mouseEnter(container);

      // Wait a moment to ensure the indicator would have appeared
      await new Promise(resolve => setTimeout(resolve, 100));

      expect(screen.queryByTestId('branch-insertion-button')).toBeFalsy();
    });

    it('shows disabled button when alwaysVisible and disabled', () => {
      render(() => (
        <BranchInsertionPoint position={0} onBranch={() => {}} disabled alwaysVisible />
      ));

      const button = screen.getByTestId('branch-insertion-button');
      expect(button).toBeTruthy();
      expect(button.hasAttribute('disabled')).toBe(true);
    });

    it('applies disabled styling', () => {
      render(() => (
        <BranchInsertionPoint position={0} onBranch={() => {}} disabled alwaysVisible />
      ));

      const button = screen.getByTestId('branch-insertion-button');
      expect(button.classList.contains('cursor-not-allowed')).toBe(true);
      expect(button.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('Pending fork marker (TDP-AREQ7)', () => {
    it('shows "Fork starts here" instead of the hover indicator', () => {
      render(() => <BranchInsertionPoint position={2} onBranch={() => {}} pending />);
      const marker = screen.getByTestId('fork-marker');
      expect(marker.textContent).toContain('Fork starts here');
      expect(screen.queryByTestId('branch-insertion-point')).toBeNull();
      // A divider, not an edge accent.
      expect(marker.className).not.toMatch(/border-l/);
    });

    it('its × (named "Cancel the fork") cancels the fork', () => {
      const onCancel = vi.fn();
      render(() => (
        <BranchInsertionPoint position={2} onBranch={() => {}} pending onCancel={onCancel} />
      ));
      fireEvent.click(screen.getByRole('button', { name: 'Cancel the fork' }));
      expect(onCancel).toHaveBeenCalledTimes(1);
    });
  });

  describe('Keyboard Accessibility', () => {
    it('calls onBranch on Enter key', async () => {
      const onBranch = vi.fn();

      render(() => <BranchInsertionPoint position={2} onBranch={onBranch} alwaysVisible />);

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.keyDown(button, { key: 'Enter' });

      expect(onBranch).toHaveBeenCalledTimes(1);
      expect(onBranch).toHaveBeenCalledWith(2);
    });

    it('calls onBranch on Space key', async () => {
      const onBranch = vi.fn();

      render(() => <BranchInsertionPoint position={1} onBranch={onBranch} alwaysVisible />);

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.keyDown(button, { key: ' ' });

      expect(onBranch).toHaveBeenCalledTimes(1);
      expect(onBranch).toHaveBeenCalledWith(1);
    });

    it('does not call onBranch on other keys', async () => {
      const onBranch = vi.fn();

      render(() => <BranchInsertionPoint position={0} onBranch={onBranch} alwaysVisible />);

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.keyDown(button, { key: 'Tab' });
      await fireEvent.keyDown(button, { key: 'a' });
      await fireEvent.keyDown(button, { key: 'Escape' });

      expect(onBranch).not.toHaveBeenCalled();
    });

    it('does not respond to keyboard when disabled', async () => {
      const onBranch = vi.fn();

      render(() => (
        <BranchInsertionPoint position={0} onBranch={onBranch} disabled alwaysVisible />
      ));

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.keyDown(button, { key: 'Enter' });
      await fireEvent.keyDown(button, { key: ' ' });

      expect(onBranch).not.toHaveBeenCalled();
    });

    it('shows indicator on focus', async () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} />);

      const container = screen.getByTestId('branch-insertion-point');
      await fireEvent.mouseEnter(container);

      await waitFor(() => {
        const button = screen.getByTestId('branch-insertion-button');
        expect(button).toBeTruthy();
      });

      const button = screen.getByTestId('branch-insertion-button');
      await fireEvent.focus(button);

      // Button should remain visible after focus
      expect(screen.getByTestId('branch-insertion-button')).toBeTruthy();
    });
  });

  describe('Aria Labels', () => {
    it('has appropriate aria-label', () => {
      render(() => <BranchInsertionPoint position={7} onBranch={() => {}} alwaysVisible />);

      const button = screen.getByTestId('branch-insertion-button');
      expect(button.getAttribute('aria-label')).toBe('Fork from position 7');
    });
  });

  describe('Content Display', () => {
    it('shows "Fork here" text in indicator', () => {
      render(() => <BranchInsertionPoint position={0} onBranch={() => {}} alwaysVisible />);

      const content = screen.getByTestId('branch-indicator-content');
      expect(content.textContent).toContain('Fork here');
    });
  });
});
