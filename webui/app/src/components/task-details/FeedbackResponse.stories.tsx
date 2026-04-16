/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FeedbackResponse.
 *
 * Demonstrates the inline feedback response form in all feedback types:
 * confirmation (approve/reject), options (radio), question (textarea),
 * information (acknowledge), and with a content link.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { FeedbackResponse } from './FeedbackResponse';

// =============================================================================
// Standalone story component
// =============================================================================

const FeedbackResponseStory = (props: {
  feedbackId: string;
  feedbackType: 'confirmation' | 'options' | 'question' | 'information';
  question: string;
  options?: Array<{ id: string; label: string }>;
  contentUrl?: string;
}) => {
  const handleRespond = (feedbackId: string, response: Record<string, unknown>) => {
    console.log('Responded to feedback:', feedbackId, response);
  };

  return (
    <div class="max-w-md">
      <FeedbackResponse
        feedbackId={props.feedbackId}
        feedbackType={props.feedbackType}
        question={props.question}
        {...(props.options != null ? { options: props.options } : {})}
        {...(props.contentUrl != null ? { contentUrl: props.contentUrl } : {})}
        onRespond={handleRespond}
      />
    </div>
  );
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/TaskDetails/FeedbackResponse',
  component: FeedbackResponseStory,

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
} satisfies Meta<typeof FeedbackResponseStory>;

type Story = StoryObj<typeof FeedbackResponseStory>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Confirmation type -- Approve/Reject buttons.
 */
export const Confirmation: Story = {
  args: {
    feedbackId: 'fb-001',
    feedbackType: 'confirmation',
    question: 'Should we proceed with deploying to production?',
  },
};

/**
 * Options type -- Radio button selection.
 */
export const Options: Story = {
  args: {
    feedbackId: 'fb-002',
    feedbackType: 'options',
    question: 'Which authentication method should we use?',
    options: [
      { id: 'jwt', label: 'JWT Tokens' },
      { id: 'sessions', label: 'Session Cookies' },
      { id: 'oauth', label: 'OAuth 2.0' },
    ],
  },
};

/**
 * Question type -- Free-form text input.
 */
export const Question: Story = {
  args: {
    feedbackId: 'fb-003',
    feedbackType: 'question',
    question: 'What naming convention should we use for the database tables?',
  },
};

/**
 * Information type -- Acknowledge button only.
 */
export const Information: Story = {
  args: {
    feedbackId: 'fb-004',
    feedbackType: 'information',
    question: 'Migration completed successfully. 42 records were updated.',
  },
};

/**
 * With a content link -- Shows "View detailed content" link alongside the form.
 */
export const WithContentLink: Story = {
  args: {
    feedbackId: 'fb-005',
    feedbackType: 'confirmation',
    question: 'Please review the proposed schema changes before approving.',
    contentUrl: 'https://example.com/schema-changes',
  },
};
