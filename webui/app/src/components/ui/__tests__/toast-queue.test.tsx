/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M8: Toast Queue Logic Tests
 *
 * Tests ToastContext queue management logic including:
 * - Adding toasts to the queue
 * - Manual dismiss via removeToast
 * - FIFO ordering (first in, first out)
 * - Queue state management
 *
 * Architecture:
 * - Tests use SolidJS createRoot for reactive context
 * - Tests focus on ToastContext queue state management (not component rendering)
 * - Auto-dismiss timing is tested in Toast.test.tsx (component-level)
 * - Visual appearance is covered by Playwright tests (toast-visual.spec.ts)
 *
 * Component Structure:
 * - ToastProvider: Context provider that manages toast queue state
 * - ToastContext: Reactive context with addToast/removeToast operations
 * - ToastItem component: Handles auto-dismiss timers (tested in Toast.test.tsx)
 *
 * Testing Strategy:
 * - Test queue state (toasts array) via ToastContext API
 * - Verify toast IDs, messages, types, and ordering
 * - Test add/remove operations
 * - Note: Auto-dismiss is a component-level concern (ToastItem), not queue logic
 *
 * PRD Requirements (WebUI-PRD.md lines 447-454):
 * - Toast queue manages multiple toasts
 * - FIFO ordering (oldest toasts shown first, newest at bottom)
 * - Toasts can be manually dismissed
 * - Non-intrusive design (managed by ToastContainer positioning)
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { createRoot } from 'solid-js';
import { render } from '@solidjs/testing-library';
import { ToastProvider, useToast } from '~/contexts/ToastContext';

describe('M8: Toast Queue Logic Tests', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  /**
   * Verification Test 1: test_toast_queue_add
   * Tests that toasts are correctly added to the queue
   */
  it('test_toast_queue_add - Tests toast is added to queue', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider and get context
        let toastContext: ReturnType<typeof useToast>;

        // Render provider and capture context
        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Act - Add toast to queue
        toastContext!.addToast('info', 'Test message');

        // Assert - Verify toast was added
        const toasts = toastContext!.toasts();
        expect(toasts).toHaveLength(1);
        expect(toasts[0]).toMatchObject({
          type: 'info',
          message: 'Test message',
        });
        expect(toasts[0]?.id).toBeDefined();
        expect(typeof toasts[0]?.id).toBe('string');
      } finally {
        dispose();
      }
    });
  });

  /**
   * Verification Test 2: test_toast_auto_dismiss
   * Tests that toasts auto-dismiss after configured time (5 seconds default)
   *
   * Note: This tests the integration between ToastContext (queue) and ToastContainer
   * (rendering with auto-dismiss). The ToastItem component handles the actual timer.
   */
  it('test_toast_auto_dismiss - Tests toast auto-dismisses after configured time', async () => {
    return createRoot(async dispose => {
      try {
        // Arrange - Create ToastProvider with ToastContainer
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        // Render with ToastContainer to enable auto-dismiss (ToastItem component)
        render(() => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        ));

        // Act - Add toast with default duration (5000ms)
        toastContext!.addToast('success', 'Auto-dismiss test');

        // Assert - Toast is in queue initially
        expect(toastContext!.toasts()).toHaveLength(1);

        // Advance time by 4 seconds (not enough for auto-dismiss)
        vi.advanceTimersByTime(4000);

        // Toast should still be visible
        expect(toastContext!.toasts()).toHaveLength(1);

        // Advance time by 1 more second (total 5 seconds - should trigger dismiss)
        vi.advanceTimersByTime(1000);

        // Advance time by 300ms for fade-out animation
        vi.advanceTimersByTime(300);

        // Wait for next tick for removal callback to execute
        await vi.runAllTimersAsync();

        // Toast should be removed from queue
        expect(toastContext!.toasts()).toHaveLength(0);
      } finally {
        dispose();
      }
    });
  });

  /**
   * Verification Test 3: test_toast_manual_dismiss
   * Tests that toasts can be manually dismissed via removeToast()
   */
  it('test_toast_manual_dismiss - Tests toast can be manually dismissed', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Add toast to queue
        toastContext!.addToast('error', 'Manual dismiss test');

        const toasts = toastContext!.toasts();
        expect(toasts).toHaveLength(1);

        const toastId = toasts[0]!.id;

        // Act - Manually dismiss toast
        toastContext!.removeToast(toastId);

        // Assert - Toast removed immediately (no delay)
        expect(toastContext!.toasts()).toHaveLength(0);
      } finally {
        dispose();
      }
    });
  });

  /**
   * Verification Test 4: test_toast_queue_ordering
   * Tests that toast queue maintains FIFO order (first in, first out)
   */
  it('test_toast_queue_ordering - Tests toast queue maintains FIFO order', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Act - Add multiple toasts in sequence
        toastContext!.addToast('info', 'First toast');
        toastContext!.addToast('success', 'Second toast');
        toastContext!.addToast('warning', 'Third toast');

        // Assert - Verify FIFO ordering
        const toasts = toastContext!.toasts();
        expect(toasts).toHaveLength(3);

        // First toast added should be first in array
        expect(toasts[0]?.message).toBe('First toast');
        expect(toasts[0]?.type).toBe('info');

        // Second toast added should be second in array
        expect(toasts[1]?.message).toBe('Second toast');
        expect(toasts[1]?.type).toBe('success');

        // Third toast added should be third in array
        expect(toasts[2]?.message).toBe('Third toast');
        expect(toasts[2]?.type).toBe('warning');

        // Verify all toasts have unique IDs
        const ids = toasts.map(t => t.id);
        const uniqueIds = new Set(ids);
        expect(uniqueIds.size).toBe(3);
      } finally {
        dispose();
      }
    });
  });

  /**
   * Additional Test: Verify toast with custom duration
   * Tests that toasts can have custom auto-dismiss timing
   */
  it('test_toast_custom_duration - Tests toast with custom auto-dismiss duration', async () => {
    return createRoot(async dispose => {
      try {
        // Arrange - Create ToastProvider with ToastContainer
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        render(() => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        ));

        // Act - Add toast with custom duration (3000ms)
        toastContext!.addToast('info', 'Custom duration test', 3000);

        // Assert - Toast is in queue
        expect(toastContext!.toasts()).toHaveLength(1);

        // Advance time by 2 seconds (not enough)
        vi.advanceTimersByTime(2000);
        expect(toastContext!.toasts()).toHaveLength(1);

        // Advance time by 1 more second (total 3 seconds)
        vi.advanceTimersByTime(1000);

        // Advance time by 300ms for fade-out
        vi.advanceTimersByTime(300);

        // Wait for removal callback
        await vi.runAllTimersAsync();

        // Toast should be removed
        expect(toastContext!.toasts()).toHaveLength(0);
      } finally {
        dispose();
      }
    });
  });

  /**
   * Additional Test: Verify toast with actions
   * Tests that toasts can have action buttons with custom callbacks
   */
  it('test_toast_with_actions - Tests toast with action buttons', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Act - Add toast with actions
        const mockCallback = vi.fn();
        toastContext!.addToastWithActions(
          'error',
          'Error with actions',
          [
            { label: 'Retry', onClick: mockCallback, variant: 'primary' },
            { label: 'Cancel', onClick: vi.fn(), variant: 'secondary' },
          ],
          5000,
        );

        // Assert - Toast was added with actions
        const toasts = toastContext!.toasts();
        expect(toasts).toHaveLength(1);
        expect(toasts[0]?.message).toBe('Error with actions');
        expect(toasts[0]?.actions).toHaveLength(2);
        expect(toasts[0]?.actions?.[0]?.label).toBe('Retry');
        expect(toasts[0]?.actions?.[1]?.label).toBe('Cancel');
      } finally {
        dispose();
      }
    });
  });

  /**
   * Additional Test: Verify multiple toast types
   * Tests all toast types (success, error, info, warning)
   */
  it('test_toast_multiple_types - Tests different toast types in queue', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Act - Add toasts of all types
        toastContext!.addToast('success', 'Success message');
        toastContext!.addToast('error', 'Error message');
        toastContext!.addToast('info', 'Info message');
        toastContext!.addToast('warning', 'Warning message');

        // Assert - All toasts added with correct types
        const toasts = toastContext!.toasts();
        expect(toasts).toHaveLength(4);

        const types = toasts.map(t => t.type);
        expect(types).toEqual(['success', 'error', 'info', 'warning']);

        const messages = toasts.map(t => t.message);
        expect(messages).toEqual([
          'Success message',
          'Error message',
          'Info message',
          'Warning message',
        ]);
      } finally {
        dispose();
      }
    });
  });

  /**
   * Additional Test: Verify queue capacity
   * Tests behavior when queue has many toasts (max 3 visible per PRD)
   * Note: The rendering layer (ToastContainer) limits visible toasts to 3,
   * but the queue itself can hold more toasts.
   */
  it('test_toast_queue_capacity - Tests queue with multiple toasts', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Act - Add 5 toasts
        for (let i = 1; i <= 5; i++) {
          toastContext!.addToast('info', `Toast ${i}`);
        }

        // Assert - All toasts are in the queue
        const toasts = toastContext!.toasts();
        expect(toasts).toHaveLength(5);

        // Verify ordering is maintained
        for (let i = 0; i < 5; i++) {
          expect(toasts[i]?.message).toBe(`Toast ${i + 1}`);
        }

        // Note: Visual limiting to 3 toasts is handled by ToastContainer CSS,
        // not by the queue state. The queue maintains all toasts.
      } finally {
        dispose();
      }
    });
  });

  /**
   * Additional Test: Verify removeToast with non-existent ID
   * Tests that removeToast handles invalid IDs gracefully
   */
  it('test_toast_remove_invalid_id - Tests removeToast with non-existent ID', () => {
    return createRoot(dispose => {
      try {
        // Arrange - Create ToastProvider
        let toastContext: ReturnType<typeof useToast>;

        const TestComponent = () => {
          toastContext = useToast();
          return null;
        };

        const Provider = () => (
          <ToastProvider>
            <TestComponent />
          </ToastProvider>
        );

        Provider();

        // Add a toast
        toastContext!.addToast('info', 'Test toast');
        expect(toastContext!.toasts()).toHaveLength(1);

        // Act - Try to remove toast with non-existent ID
        toastContext!.removeToast('non-existent-id');

        // Assert - Original toast still in queue (no error thrown)
        expect(toastContext!.toasts()).toHaveLength(1);
        expect(toastContext!.toasts()[0]?.message).toBe('Test toast');
      } finally {
        dispose();
      }
    });
  });
});
