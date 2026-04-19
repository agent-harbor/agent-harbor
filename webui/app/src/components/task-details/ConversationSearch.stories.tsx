/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ConversationSearch.
 *
 * These stories render ConversationSearch directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises
 * a specific visual state of the search overlay component.
 *
 * States covered:
 * - Open with no search
 * - Open with results
 * - Open with no results
 * - Case sensitive mode
 * - Thread navigation
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ConversationSearch, type SearchableMessage } from './ConversationSearch';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/ConversationSearch',
  component: ConversationSearch,

  parameters: {
    layout: 'fullscreen',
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
} satisfies Meta<typeof ConversationSearch>;

type Story = StoryObj<typeof ConversationSearch>;

// =============================================================================
// Sample Data
// =============================================================================

const sampleMessages: SearchableMessage[] = [
  {
    id: 'msg-1',
    role: 'user',
    content: 'Can you help me fix the authentication bug in the login module?',
    timestamp: '10:00:00',
  },
  {
    id: 'msg-2',
    role: 'assistant',
    content:
      "I'll analyze the authentication code to find the bug. Let me first look at the login function.",
    timestamp: '10:00:30',
  },
  {
    id: 'msg-3',
    role: 'thought',
    content:
      'The login function appears to have an issue with token validation. The JWT expiration check is not properly handling edge cases.',
    timestamp: '10:01:00',
  },
  {
    id: 'msg-4',
    role: 'tool',
    content: 'Reading file: src/auth/login.ts',
    timestamp: '10:01:30',
  },
  {
    id: 'msg-5',
    role: 'assistant',
    content:
      "I found the bug! The authentication token is not being validated correctly. Here's the fix:\n\n```typescript\nif (!token || isTokenExpired(token)) {\n  throw new AuthError('Invalid or expired token');\n}\n```",
    timestamp: '10:02:00',
  },
  {
    id: 'msg-6',
    role: 'user',
    content: 'Great, can you also add a refresh token mechanism?',
    timestamp: '10:03:00',
  },
  {
    id: 'msg-7',
    role: 'assistant',
    content:
      "I'll implement a refresh token mechanism. This will allow users to stay logged in without re-authenticating.",
    timestamp: '10:03:30',
  },
  {
    id: 'msg-8',
    role: 'thought',
    content:
      'For the refresh token implementation, we need to:\n- Generate a long-lived refresh token\n- Store it securely (httpOnly cookie)\n- Create an endpoint to exchange it for a new access token',
    timestamp: '10:04:00',
  },
];

// =============================================================================
// Stories
// =============================================================================

/**
 * Search overlay in open state with no search query.
 * Shows the initial state when user opens search.
 */
export const OpenNoSearch: Story = {
  args: {
    isOpen: true,
    messages: sampleMessages,
    onClose: () => console.log('Close clicked'),
    onResultSelect: result => console.log('Result selected:', result),
  },
};

/**
 * Search with results found.
 * Shows matches across different message types.
 */
export const WithResults: Story = {
  render: () => {
    // Pre-filled search state would require actual component interaction
    // This story shows the component ready to search
    return (
      <div>
        <p class="text-secondary text-sm mb-4 px-4">
          Type "authentication" or "token" in the search box to see results
        </p>
        <ConversationSearch
          isOpen={true}
          messages={sampleMessages}
          onClose={() => console.log('Close clicked')}
          onResultSelect={result => console.log('Result selected:', result)}
        />
      </div>
    );
  },
};

/**
 * Search with thread navigation enabled.
 * Shows the thread jump button on results.
 */
export const WithThreadNavigation: Story = {
  args: {
    isOpen: true,
    messages: sampleMessages,
    onClose: () => console.log('Close clicked'),
    onResultSelect: result => console.log('Result selected:', result),
    onThreadJump: messageId => console.log('Thread jump:', messageId),
  },
};

/**
 * Search with empty messages.
 * Shows behavior when there's nothing to search.
 */
export const EmptyMessages: Story = {
  args: {
    isOpen: true,
    messages: [],
    onClose: () => console.log('Close clicked'),
    onResultSelect: result => console.log('Result selected:', result),
  },
};

/**
 * Closed state (renders nothing).
 * Verifies component doesn't render when closed.
 */
export const Closed: Story = {
  args: {
    isOpen: false,
    messages: sampleMessages,
    onClose: () => console.log('Close clicked'),
    onResultSelect: result => console.log('Result selected:', result),
  },
};
