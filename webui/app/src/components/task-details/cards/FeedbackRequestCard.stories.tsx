/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FeedbackRequestCard.
 *
 * These stories render FeedbackRequestCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the feedback request card.
 *
 * States covered:
 * - Pending with predefined choices
 * - Pending with free-text only
 * - Responded (showing submitted response)
 * - Long question text
 * - With additional context block
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FeedbackRequestCard } from './FeedbackRequestCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/FeedbackRequestCard',
  component: FeedbackRequestCard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page">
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
} satisfies Meta<typeof FeedbackRequestCard>;

type Story = StoryObj<typeof FeedbackRequestCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Pending feedback with predefined choices.
 * Shows radio-style option buttons alongside a text input.
 */
export const PendingWithChoices: Story = {
  args: {
    question:
      'The test suite has 3 failing tests after the refactor. Should I: (1) fix them to match the new behavior, (2) update the test expectations, or (3) skip them and create a follow-up task?',
    choices: [
      'Fix tests to match new behavior',
      'Update test expectations',
      'Skip and create follow-up',
    ],
    status: 'pending',
    timestamp: '10:23:15',
    onSubmit: (response: string, selectedChoice?: string) =>
      alert(`Submitted: "${response}" (choice: ${selectedChoice ?? 'none'})`),
  },
};

/**
 * Pending feedback with free-text only.
 * No predefined choices, just a text area for the response.
 */
export const PendingFreeText: Story = {
  args: {
    question:
      'The test suite has 3 failing tests after the refactor. Should I: (1) fix them to match the new behavior, (2) update the test expectations, or (3) skip them and create a follow-up task?',
    status: 'pending',
    timestamp: '10:24:00',
    onSubmit: (response: string) => alert(`Submitted: "${response}"`),
  },
};

/**
 * Responded feedback showing the submitted response.
 */
export const Responded: Story = {
  args: {
    question:
      'The test suite has 3 failing tests after the refactor. Should I: (1) fix them to match the new behavior, (2) update the test expectations, or (3) skip them and create a follow-up task?',
    choices: [
      'Fix tests to match new behavior',
      'Update test expectations',
      'Skip and create follow-up',
    ],
    status: 'responded',
    selectedChoice: 'Fix tests to match new behavior',
    response:
      'Fix the tests to match the new behavior. The new opaque token format is intentional.',
    timestamp: '10:25:00',
  },
};

/**
 * Long question text that wraps across multiple lines.
 */
export const LongQuestion: Story = {
  args: {
    question: `I've completed the initial analysis of the codebase and identified several architectural issues that need to be addressed before proceeding with the feature implementation. The main concerns are:

1. The authentication middleware is tightly coupled with the session storage layer, making it difficult to swap out the storage backend without modifying the middleware.

2. The database migration scripts are not idempotent, which means running them multiple times could result in data corruption.

3. The API response format is inconsistent across different endpoints -- some return wrapped objects while others return raw arrays.

How would you like me to prioritize these issues? Should I address them all before starting the new feature, or tackle them incrementally alongside the feature work?`,
    status: 'pending',
    timestamp: '10:26:00',
    onSubmit: (response: string) => alert(`Submitted: "${response}"`),
  },
};

/**
 * Feedback with additional context block providing background information.
 */
export const WithContext: Story = {
  args: {
    question:
      'The test suite has 3 failing tests after the refactor. Should I: (1) fix them to match the new behavior, (2) update the test expectations, or (3) skip them and create a follow-up task?',
    choices: [
      'Fix tests to match new behavior',
      'Update test expectations',
      'Skip and create follow-up',
    ],
    context:
      'The refactored authentication module changed the session token format from JWT to opaque tokens. Tests in `tests/auth/session.test.ts` assert specific JWT claims that no longer exist.',
    status: 'pending',
    timestamp: '10:27:00',
    onSubmit: (response: string, selectedChoice?: string) =>
      alert(`Submitted: "${response}" (choice: ${selectedChoice ?? 'none'})`),
  },
};
