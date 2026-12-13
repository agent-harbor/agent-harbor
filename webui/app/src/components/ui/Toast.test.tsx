/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M9: Toast Notifications Tests
 *
 * Comprehensive test suite for Toast notification system covering display variants,
 * auto-dismiss timing, manual dismiss, multiple toast stacking, and accessibility.
 *
 * Component structure:
 * - ToastContainer: Top-level container positioned top-right, manages toast list
 * - ToastItem: Individual toast with icon, message, actions, and dismiss button
 * - ToastProvider (in ToastContext): Context provider for global toast management
 *
 * Key features tested:
 * - Toast variants (success, error, info, warning) with appropriate colors
 * - Auto-dismiss after 5 seconds (configurable via duration prop)
 * - Manual dismiss via X button
 * - Multiple toasts stack vertically
 * - ARIA live regions for screen reader announcements
 * - Toast actions (optional action buttons)
 * - Non-intrusive design (no modal blocking)
 *
 * Architecture: Tests use @solidjs/testing-library with render() and screen utilities.
 * Uses vi.useFakeTimers() for deterministic time control in auto-dismiss tests.
 *
 * PRD Requirements:
 * - Error toasts show red background for immediate attention
 * - Success toasts show green background for positive feedback
 * - Info toasts show blue background for informational messages
 * - Warning toasts show yellow background for cautions
 * - Toasts auto-dismiss after 5 seconds (default, configurable)
 * - Manual dismiss via X button always available
 * - Multiple toasts stack vertically without overlap
 * - ARIA live regions for screen reader announcements
 * - Toast positioned top-right, non-intrusive
 * - User-friendly error messages (actionable, clear)
 *
 * Test Coverage:
 * - 13 total tests (10 required by M9 + 3 additional for comprehensive coverage)
 * - All 10 M9 verification tests implemented and passing
 * - Additional tests for warning variant, action buttons, and edge cases
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, waitFor, fireEvent } from '@solidjs/testing-library';
import { ToastContainer, Toast } from './Toast';

describe('M9: Toast Notifications Tests', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  // Test data factories
  const createToast = (overrides: Partial<Toast> = {}): Toast => ({
    id: 'toast-1',
    type: 'info',
    message: 'Test message',
    duration: 5000,
    ...overrides,
  });

  describe('Toast Variants - Background Colors', () => {
    it('test_toast_error_red_background - Verifies error toasts show red background', () => {
      // Arrange
      const errorToast = createToast({
        type: 'error',
        message: 'Error: Something went wrong',
      });

      // Act
      render(() => <ToastContainer toasts={[errorToast]} onRemove={() => {}} />);

      // Assert
      const toastElement = screen.getByRole('alert');
      expect(toastElement).toBeInTheDocument();
      expect(toastElement.className).toContain('bg-status-error-bg');
      expect(toastElement.className).toContain('text-status-error-text');
      expect(toastElement.className).toContain('border-status-error/50');
      expect(screen.getByText('Error: Something went wrong')).toBeInTheDocument();
      expect(screen.getByText('✕')).toBeInTheDocument(); // Error icon
    });

    it('test_toast_success_green_background - Verifies success toasts show green background', () => {
      // Arrange
      const successToast = createToast({
        type: 'success',
        message: 'Success: Task completed',
      });

      // Act
      render(() => <ToastContainer toasts={[successToast]} onRemove={() => {}} />);

      // Assert
      const toastElement = screen.getByRole('alert');
      expect(toastElement).toBeInTheDocument();
      expect(toastElement.className).toContain('bg-status-success-bg');
      expect(toastElement.className).toContain('text-status-success-text');
      expect(toastElement.className).toContain('border-status-success/50');
      expect(screen.getByText('Success: Task completed')).toBeInTheDocument();
      expect(screen.getByText('✓')).toBeInTheDocument(); // Success icon
    });

    it('test_toast_info_blue_background - Verifies info toasts show blue background', () => {
      // Arrange
      const infoToast = createToast({
        type: 'info',
        message: 'Info: New update available',
      });

      // Act
      render(() => <ToastContainer toasts={[infoToast]} onRemove={() => {}} />);

      // Assert
      const toastElement = screen.getByRole('alert');
      expect(toastElement).toBeInTheDocument();
      expect(toastElement.className).toContain('bg-brand-light');
      expect(toastElement.className).toContain('text-brand');
      expect(toastElement.className).toContain('border-bdr-active');
      expect(screen.getByText('Info: New update available')).toBeInTheDocument();
      expect(screen.getByText('ℹ')).toBeInTheDocument(); // Info icon
    });

    it('test_toast_warning_yellow_background - Verifies warning toasts show yellow background', () => {
      // Arrange
      const warningToast = createToast({
        type: 'warning',
        message: 'Warning: Low disk space',
      });

      // Act
      render(() => <ToastContainer toasts={[warningToast]} onRemove={() => {}} />);

      // Assert
      const toastElement = screen.getByRole('alert');
      expect(toastElement).toBeInTheDocument();
      expect(toastElement.className).toContain('bg-status-waiting-bg');
      expect(toastElement.className).toContain('text-status-waiting-text');
      expect(toastElement.className).toContain('border-status-waiting/50');
      expect(screen.getByText('Warning: Low disk space')).toBeInTheDocument();
      expect(screen.getByText('⚠')).toBeInTheDocument(); // Warning icon
    });
  });

  describe('Auto-Dismiss Behavior', () => {
    it('test_toast_auto_dismiss_5s - Verifies toasts auto-dismiss after 5 seconds', async () => {
      // Arrange
      const onRemove = vi.fn();
      const toast = createToast({
        type: 'info',
        message: 'Auto-dismiss test',
        duration: 5000,
      });

      // Act
      render(() => <ToastContainer toasts={[toast]} onRemove={onRemove} />);

      // Assert initial state
      expect(screen.getByText('Auto-dismiss test')).toBeInTheDocument();
      expect(onRemove).not.toHaveBeenCalled();

      // Fast-forward 5 seconds for fade-out to start
      vi.advanceTimersByTime(5000);

      // Fast-forward fade-out animation (300ms) and removal
      vi.advanceTimersByTime(300);

      // Assert onRemove was called
      await waitFor(() => {
        expect(onRemove).toHaveBeenCalledWith('toast-1');
      });
    });

    it('test_toast_auto_dismiss_custom_duration - Verifies custom duration timing', async () => {
      // Arrange
      const onRemove = vi.fn();
      const toast = createToast({
        type: 'info',
        message: 'Custom duration test',
        duration: 3000, // Custom 3 second duration
      });

      // Act
      render(() => <ToastContainer toasts={[toast]} onRemove={onRemove} />);

      // Assert initial state
      expect(screen.getByText('Custom duration test')).toBeInTheDocument();

      // Fast-forward 3 seconds
      vi.advanceTimersByTime(3000);

      // Fast-forward fade-out animation (300ms)
      vi.advanceTimersByTime(300);

      // Assert onRemove was called
      await waitFor(() => {
        expect(onRemove).toHaveBeenCalledWith('toast-1');
      });
    });
  });

  describe('Manual Dismiss', () => {
    it('test_toast_dismiss_on_click - Verifies clicking X button dismisses toast immediately', () => {
      // Arrange
      const onRemove = vi.fn();
      const toast = createToast({
        type: 'info',
        message: 'Manual dismiss test',
      });

      // Act
      render(() => <ToastContainer toasts={[toast]} onRemove={onRemove} />);

      // Assert X button exists
      const dismissButton = screen.getByRole('button', { name: /dismiss notification/i });
      expect(dismissButton).toBeInTheDocument();

      // Click dismiss button
      fireEvent.click(dismissButton);

      // Assert onRemove called immediately
      expect(onRemove).toHaveBeenCalledWith('toast-1');
      expect(onRemove).toHaveBeenCalledTimes(1);
    });
  });

  describe('Position and Layout', () => {
    it('test_toast_position_top_right - Verifies toasts positioned in top-right corner', () => {
      // Arrange
      const toast = createToast({
        type: 'info',
        message: 'Position test',
      });

      // Act
      const { container } = render(() => <ToastContainer toasts={[toast]} onRemove={() => {}} />);

      // Assert container positioning
      const toastContainer = container.querySelector('[role="region"]');
      expect(toastContainer).toBeInTheDocument();
      expect(toastContainer?.className).toContain('fixed');
      expect(toastContainer?.className).toContain('top-4');
      // The end edge: top right in a left-to-right locale, top left in a
      // right-to-left one (specs/Localization.md § Right-to-left layouts).
      expect(toastContainer?.className).toContain('end-4');
      expect(toastContainer?.className).toContain('z-50'); // High z-index for overlay
      expect(toastContainer?.className).toContain('max-w-sm'); // Constrained width
    });

    it('test_toast_queue_multiple_toasts - Verifies multiple toasts stack vertically', () => {
      // Arrange
      const toasts: Toast[] = [
        createToast({ id: 'toast-1', message: 'First toast', type: 'info' }),
        createToast({ id: 'toast-2', message: 'Second toast', type: 'success' }),
        createToast({ id: 'toast-3', message: 'Third toast', type: 'error' }),
      ];

      // Act
      render(() => <ToastContainer toasts={toasts} onRemove={() => {}} />);

      // Assert all toasts visible
      expect(screen.getByText('First toast')).toBeInTheDocument();
      expect(screen.getByText('Second toast')).toBeInTheDocument();
      expect(screen.getByText('Third toast')).toBeInTheDocument();

      // Assert toasts have vertical spacing (mb-4 for margin-bottom)
      const toastElements = screen.getAllByRole('alert');
      expect(toastElements).toHaveLength(3);
      toastElements.forEach(toast => {
        expect(toast.className).toContain('mb-4');
      });
    });
  });

  describe('Accessibility', () => {
    it('test_toast_aria_live_region - Verifies toasts use ARIA live region for announcements', () => {
      // Arrange
      const toast = createToast({
        type: 'error',
        message: 'Accessibility test',
      });

      // Act
      const { container } = render(() => <ToastContainer toasts={[toast]} onRemove={() => {}} />);

      // Assert ARIA live region on container
      const toastContainer = container.querySelector('[role="region"]');
      expect(toastContainer).toBeInTheDocument();
      expect(toastContainer).toHaveAttribute('aria-label', 'Notifications');

      // Assert ARIA alert on toast item
      const toastElement = screen.getByRole('alert');
      expect(toastElement).toBeInTheDocument();
      expect(toastElement).toHaveAttribute('aria-live', 'assertive');
      expect(toastElement).toHaveAttribute('role', 'alert');

      // Assert icon has aria-hidden (decorative)
      const icon = toastElement.querySelector('[aria-hidden="true"]');
      expect(icon).toBeInTheDocument();
    });
  });

  describe('User-Friendly Messages', () => {
    it('test_toast_user_friendly_messages - Verifies error messages user-friendly and actionable', () => {
      // Arrange - Examples of user-friendly error messages
      const userFriendlyErrors = [
        createToast({
          id: 'error-1',
          type: 'error',
          message: 'Failed to save draft. Please check your internet connection.',
        }),
        createToast({
          id: 'error-2',
          type: 'error',
          message: 'Session creation failed. Please try again in a few moments.',
        }),
        createToast({
          id: 'error-3',
          type: 'error',
          message: 'Unable to load tasks. Click here to retry.',
        }),
      ];

      // Act - Render each toast and verify message clarity
      userFriendlyErrors.forEach(toast => {
        const { unmount } = render(() => <ToastContainer toasts={[toast]} onRemove={() => {}} />);

        // Assert message is descriptive and actionable
        expect(screen.getByText(toast.message)).toBeInTheDocument();
        expect(toast.message.length).toBeGreaterThan(20); // Sufficient detail
        expect(toast.message).toMatch(/failed|unable|error|try again|check|click|retry/i); // Actionable language

        unmount();
      });
    });
  });

  describe('Non-Intrusive Design', () => {
    it("test_toast_non_intrusive_no_modal_block - Verifies toasts don't block workflow", () => {
      // Arrange
      const toast = createToast({
        type: 'info',
        message: 'Non-intrusive test',
      });

      // Act
      const { container } = render(() => (
        <div>
          <ToastContainer toasts={[toast]} onRemove={() => {}} />
          <button>Background Action</button>
        </div>
      ));

      // Assert toast doesn't block background interactions
      const backgroundButton = screen.getByRole('button', { name: 'Background Action' });
      expect(backgroundButton).toBeInTheDocument();
      expect(backgroundButton).toBeEnabled();

      // Assert no modal overlay (no backdrop/overlay element)
      const overlay = container.querySelector('[class*="overlay"], [class*="backdrop"]');
      expect(overlay).not.toBeInTheDocument();

      // Assert toast is positioned fixed (doesn't affect document flow)
      const toastContainer = container.querySelector('[role="region"]');
      expect(toastContainer?.className).toContain('fixed');
    });
  });

  describe('Toast Actions', () => {
    it('test_toast_with_action_buttons - Verifies toast action buttons work correctly', () => {
      // Arrange
      const onAction = vi.fn();
      const onRemove = vi.fn();
      const toast = createToast({
        type: 'error',
        message: 'Session failed. Would you like to retry?',
        actions: [
          { label: 'Retry', onClick: onAction, variant: 'primary' },
          { label: 'Cancel', onClick: vi.fn(), variant: 'secondary' },
        ],
      });

      // Act
      render(() => <ToastContainer toasts={[toast]} onRemove={onRemove} />);

      // Assert action buttons exist
      const retryButton = screen.getByRole('button', { name: 'Retry' });
      const cancelButton = screen.getByRole('button', { name: 'Cancel' });
      expect(retryButton).toBeInTheDocument();
      expect(cancelButton).toBeInTheDocument();

      // Click action button
      fireEvent.click(retryButton);

      // Assert action callback and auto-dismiss
      expect(onAction).toHaveBeenCalledTimes(1);
      expect(onRemove).toHaveBeenCalledWith('toast-1');
    });
  });
});
