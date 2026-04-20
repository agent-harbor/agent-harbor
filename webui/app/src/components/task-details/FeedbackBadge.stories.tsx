/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FeedbackBadge.
 *
 * Demonstrates the feedback badge in various states:
 * single pending request, multiple pending requests.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { FeedbackBadge } from './FeedbackBadge';

// =============================================================================
// Standalone story component
// =============================================================================

const FeedbackBadgeStory = (props: { pendingCount: number }) => {
  return (
    <div class="flex items-center gap-4">
      <FeedbackBadge
        pendingCount={props.pendingCount}
        onClick={() => console.log('Badge clicked')}
      />
    </div>
  );
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/TaskDetails/FeedbackBadge',
  component: FeedbackBadgeStory,

  parameters: {
    layout: 'centered',
  },

  decorators: [
    (Story: () => any) => (
      <div class="bg-gray-950 p-8 rounded-xl">
        <Story />
      </div>
    ),
  ],

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof FeedbackBadgeStory>;

type Story = StoryObj<typeof FeedbackBadgeStory>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Single pending feedback request -- shows badge without count bubble.
 */
export const SinglePending: Story = {
  args: {
    pendingCount: 1,
  },
};

/**
 * Multiple pending feedback requests -- shows badge with count bubble.
 */
export const MultiplePending: Story = {
  args: {
    pendingCount: 5,
  },
};
