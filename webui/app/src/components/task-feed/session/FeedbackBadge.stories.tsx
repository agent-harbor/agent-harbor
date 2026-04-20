/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FeedbackBadge.
 *
 * These stories render FeedbackBadge directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the feedback badge.
 *
 * States covered:
 * - Pending (single request)
 * - Multiple pending requests
 * - No pending (renders nothing)
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FeedbackBadge } from './FeedbackBadge';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/FeedbackBadge',
  component: FeedbackBadge,

  decorators: [
    (Story: () => any) => (
      <div class="p-4 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof FeedbackBadge>;

type Story = StoryObj<typeof FeedbackBadge>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single pending feedback request.
 * Shows "Needs Follow-up" with pulse animation.
 */
export const Pending: Story = {
  args: {
    pendingCount: 1,
  },
};

/**
 * Multiple pending feedback requests.
 * Shows "3 pending" badge with pulse animation.
 */
export const MultiplePending: Story = {
  args: {
    pendingCount: 3,
  },
};

/**
 * No pending feedback requests.
 * Renders nothing (empty).
 */
export const NoPending: Story = {
  args: {
    pendingCount: 0,
  },
};
