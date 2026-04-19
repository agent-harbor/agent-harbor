/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for UserCard.
 *
 * These stories render UserCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the user input card.
 *
 * States covered:
 * - Text input confirmed
 * - Text input unconfirmed (optimistic)
 * - Audio input
 * - Collaborative mode (with user name)
 * - Long message content
 * - Dimmed state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { UserCard } from './UserCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/UserCard',
  component: UserCard,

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
} satisfies Meta<typeof UserCard>;

type Story = StoryObj<typeof UserCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Text input confirmed.
 * Standard confirmed message with green checkmark.
 */
export const TextConfirmed: Story = {
  args: {
    content: 'Please refactor the authentication module to use JWT tokens instead of sessions.',
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:23:15',
  },
};

/**
 * Text input unconfirmed (optimistic).
 * Shows spinner and "Sending to agent..." indicator.
 */
export const TextUnconfirmed: Story = {
  args: {
    content: 'Can you also add proper error handling to the API endpoints?',
    inputType: 'text',
    isConfirmed: false,
    timestamp: '10:24:00',
  },
};

/**
 * Audio input confirmed.
 * Voice message with microphone icon and transcription indicator.
 */
export const AudioConfirmed: Story = {
  args: {
    content:
      'I need you to look at the database module and optimize the queries for better performance.',
    inputType: 'audio',
    isConfirmed: true,
    timestamp: '10:24:30',
  },
};

/**
 * Audio input unconfirmed.
 * Voice message still being processed.
 */
export const AudioUnconfirmed: Story = {
  args: {
    content: 'Also check the caching layer and make sure it invalidates properly.',
    inputType: 'audio',
    isConfirmed: false,
    timestamp: '10:25:00',
  },
};

/**
 * Collaborative mode - text.
 * Shows user name with "JOHN WROTE" title.
 */
export const CollaborativeText: Story = {
  args: {
    content: 'Hey team, I found an issue with the payment processing. Can someone take a look?',
    inputType: 'text',
    userName: 'John',
    isConfirmed: true,
    timestamp: '10:26:00',
  },
};

/**
 * Collaborative mode - audio.
 * Shows user name with "SARAH SAID" title.
 */
export const CollaborativeAudio: Story = {
  args: {
    content:
      'I reviewed the pull request and have some suggestions for improving the code structure.',
    inputType: 'audio',
    userName: 'Sarah',
    isConfirmed: true,
    timestamp: '10:27:00',
  },
};

/**
 * Long message content.
 * Tests text wrapping with detailed instructions.
 */
export const LongMessage: Story = {
  args: {
    content: `I need comprehensive changes to the authentication system. Specifically:

1. Replace the current session-based auth with JWT tokens
2. Add refresh token rotation for better security
3. Implement proper CSRF protection
4. Add rate limiting to prevent brute force attacks
5. Create audit logs for all authentication events
6. Update the documentation to reflect these changes

Please make sure to include unit tests for all new functionality and update the API documentation accordingly. Also, ensure backward compatibility with existing clients during the transition period.`,
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:28:00',
  },
};

/**
 * Short message.
 * Minimal content.
 */
export const ShortMessage: Story = {
  args: {
    content: 'LGTM, ship it!',
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:29:00',
  },
};

/**
 * Code in message.
 * User including code snippets in their message.
 */
export const WithCodeSnippet: Story = {
  args: {
    content: `The function should look something like this:

function authenticate(token) {
  const decoded = jwt.verify(token, secret);
  return decoded.userId;
}

Can you implement this pattern throughout the codebase?`,
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:30:00',
  },
};

/**
 * Question format.
 * User asking a question to the agent.
 */
export const Question: Story = {
  args: {
    content:
      'What would be the best approach to handle concurrent database writes without causing race conditions?',
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:31:00',
  },
};

/**
 * Collaborative unconfirmed.
 * Another user's message still being sent.
 */
export const CollaborativeUnconfirmed: Story = {
  args: {
    content: 'I have a quick fix for the CSS issue we discussed earlier.',
    inputType: 'text',
    userName: 'Alex',
    isConfirmed: false,
    timestamp: '10:32:00',
  },
};

/**
 * Dimmed user card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    content: 'This was my earlier instruction before I changed the task direction.',
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Multiple line breaks.
 * Tests proper whitespace preservation.
 */
export const WithLineBreaks: Story = {
  args: {
    content: `First paragraph with some context.

Second paragraph with more details.


Third paragraph after double line break.

- Bullet point 1
- Bullet point 2
- Bullet point 3`,
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:33:00',
  },
};

/**
 * With edit-to-branch enabled (M14).
 * Shows the "Edit & Branch" button on hover.
 */
export const WithEditToBranch: Story = {
  args: {
    content: 'Please refactor the authentication module to use JWT tokens instead of sessions.',
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:23:15',
    onEditToBranch: (content: string) => alert(`Edit & Branch clicked with content: "${content}"`),
    editToBranchEnabled: true,
  },
};

/**
 * Edit-to-branch disabled.
 * No edit button shown even on hover.
 */
export const EditToBranchDisabled: Story = {
  args: {
    content: 'This message cannot be edited.',
    inputType: 'text',
    isConfirmed: true,
    timestamp: '10:24:00',
    onEditToBranch: () => {},
    editToBranchEnabled: false,
  },
};

/**
 * Edit-to-branch on unconfirmed message.
 * Button should not appear on unconfirmed messages.
 */
export const EditToBranchUnconfirmed: Story = {
  args: {
    content: 'This message is still being sent...',
    inputType: 'text',
    isConfirmed: false,
    timestamp: '10:25:00',
    onEditToBranch: () => {},
    editToBranchEnabled: true,
  },
};
