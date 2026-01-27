/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ToastContainer.
 *
 * ToastContainer is a pure presentation component that accepts an array of
 * Toast objects and an onRemove callback. Each story renders the container
 * with one or more toast items in different visual states.
 *
 * NOTE: ToastItem internally uses getLiveClock() for auto-dismiss timers.
 * In Storybook, the live clock is used, so toasts will auto-dismiss after
 * their configured duration (default 5000ms). This is acceptable for visual
 * testing -- the initial render is what matters for story snapshots.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ToastContainer, type Toast } from './Toast';

export default {
  title: 'Components/UI/Toast',
  component: ToastContainer,
  parameters: {
    layout: 'fullscreen',
  },
  decorators: [
    (Story: () => any) => (
      <div class="relative min-h-[200px] w-full bg-gray-50">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof ToastContainer>;

type Story = StoryObj<typeof ToastContainer>;

/**
 * Error toast with red styling and error icon.
 * Used for displaying failures, exceptions, and critical notifications.
 */
export const ErrorToast: Story = {
  args: {
    toasts: [
      {
        id: 'error-1',
        type: 'error',
        message: 'Failed to create task. Please try again.',
        // Use a very long duration so the toast stays visible during visual review
        duration: 999999,
      },
    ],
    onRemove: (id: string) => console.log(`[Toast story] onRemove called for: ${id}`),
  },
};

/**
 * Success toast with green styling and checkmark icon.
 * Used for confirming completed operations.
 */
export const SuccessToast: Story = {
  args: {
    toasts: [
      {
        id: 'success-1',
        type: 'success',
        message: 'Draft saved successfully.',
        duration: 999999,
      },
    ],
    onRemove: (id: string) => console.log(`[Toast story] onRemove called for: ${id}`),
  },
};

/**
 * Info toast with blue styling and info icon.
 * Used for neutral informational notifications.
 */
export const InfoToast: Story = {
  args: {
    toasts: [
      {
        id: 'info-1',
        type: 'info',
        message: 'Agent is now processing your request.',
        duration: 999999,
      },
    ],
    onRemove: (id: string) => console.log(`[Toast story] onRemove called for: ${id}`),
  },
};

/**
 * Toast with a long message to verify text wrapping and layout behavior.
 * Ensures the toast container handles lengthy content gracefully without
 * breaking its fixed-width layout.
 */
export const LongMessage: Story = {
  args: {
    toasts: [
      {
        id: 'long-1',
        type: 'warning',
        message:
          'The agent encountered an unexpected error while processing your request. ' +
          'The operation has been automatically retried 3 times but continues to fail. ' +
          'Please check your repository configuration and ensure the branch exists. ' +
          'If the problem persists, contact support with error code ERR-4821.',
        duration: 999999,
      },
    ],
    onRemove: (id: string) => console.log(`[Toast story] onRemove called for: ${id}`),
  },
};

/**
 * Multiple toasts stacked in the container.
 * Demonstrates how the fixed-position container stacks multiple notifications.
 */
export const MultipleToasts: Story = {
  args: {
    toasts: [
      {
        id: 'multi-success',
        type: 'success',
        message: 'Repository cloned successfully.',
        duration: 999999,
      },
      {
        id: 'multi-info',
        type: 'info',
        message: 'Agent starting up...',
        duration: 999999,
      },
      {
        id: 'multi-error',
        type: 'error',
        message: 'Build failed: missing dependency.',
        duration: 999999,
      },
    ],
    onRemove: (id: string) => console.log(`[Toast story] onRemove called for: ${id}`),
  },
};

/**
 * Toast with action buttons.
 * Demonstrates the action button rendering with different variants.
 */
export const WithActions: Story = {
  args: {
    toasts: [
      {
        id: 'action-1',
        type: 'error',
        message: 'Session failed unexpectedly.',
        duration: 999999,
        actions: [
          {
            label: 'Retry',
            onClick: () => console.log('[Toast story] Retry clicked'),
            variant: 'primary',
          },
          {
            label: 'Dismiss',
            onClick: () => console.log('[Toast story] Dismiss clicked'),
            variant: 'secondary',
          },
        ],
      },
    ],
    onRemove: (id: string) => console.log(`[Toast story] onRemove called for: ${id}`),
  },
};
