/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ExportDialog.
 *
 * These stories render ExportDialog directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises
 * a specific visual state of the export dialog component.
 *
 * States covered:
 * - Open with default options
 * - With different formats selected
 * - With various options toggled
 * - Large conversation
 * - Empty conversation
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ExportDialog } from './ExportDialog';
import type { ConversationData } from '~/viewmodel/conversation-export-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/ExportDialog',
  component: ExportDialog,

  parameters: {
    layout: 'fullscreen',
  },

  // The page canvas of the selected theme under the backdrop, so a light
  // dialog is seen over a light page (POP-20), as in the app.
  decorators: [
    (Story: () => any) => (
      <div class="relative h-screen w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof ExportDialog>;

type Story = StoryObj<typeof ExportDialog>;

// =============================================================================
// Sample Data
// =============================================================================

const sampleConversation: ConversationData = {
  sessionId: 'session-abc123',
  title: 'Fix authentication bug in login module',
  repositoryUrl: 'https://github.com/example/project',
  branchName: 'feature/auth-fix',
  startedAt: '2026-01-26T10:00:00Z',
  endedAt: '2026-01-26T10:30:00Z',
  messages: [
    {
      id: 'msg-1',
      role: 'user',
      content: 'Can you help me fix the authentication bug in the login module?',
      timestamp: '2026-01-26T10:00:00Z',
    },
    {
      id: 'msg-2',
      role: 'assistant',
      content:
        "I'll analyze the authentication code to find the bug. Let me first look at the login function.",
      timestamp: '2026-01-26T10:00:30Z',
    },
    {
      id: 'msg-3',
      role: 'thought',
      content:
        'The login function appears to have an issue with token validation. The JWT expiration check is not properly handling edge cases.',
      timestamp: '2026-01-26T10:01:00Z',
    },
    {
      id: 'msg-4',
      role: 'tool',
      content: 'Reading file',
      toolName: 'Read',
      toolOutput: 'export function login(credentials: Credentials): Promise<Token> { ... }',
      timestamp: '2026-01-26T10:01:30Z',
    },
    {
      id: 'msg-5',
      role: 'assistant',
      content:
        "I found the bug! The authentication token is not being validated correctly. Here's the fix:\n\n```typescript\nif (!token || isTokenExpired(token)) {\n  throw new AuthError('Invalid or expired token');\n}\n```",
      timestamp: '2026-01-26T10:02:00Z',
    },
    {
      id: 'msg-6',
      role: 'user',
      content: 'Great, can you also add a refresh token mechanism?',
      timestamp: '2026-01-26T10:03:00Z',
    },
    {
      id: 'msg-7',
      role: 'assistant',
      content:
        "I'll implement a refresh token mechanism. This will allow users to stay logged in without re-authenticating.",
      timestamp: '2026-01-26T10:03:30Z',
    },
  ],
};

const largeConversation: ConversationData = {
  ...sampleConversation,
  title: 'Implement comprehensive test suite for the entire application',
  messages: Array.from({ length: 50 }, (_, i) => ({
    id: `msg-${i}`,
    role: i % 2 === 0 ? 'user' : 'assistant',
    content:
      `This is message ${i + 1} with some content that would typically be longer in a real conversation. `.repeat(
        3,
      ),
    timestamp: new Date(Date.now() - (50 - i) * 60000).toISOString(),
  })),
};

const emptyConversation: ConversationData = {
  sessionId: 'session-empty',
  title: 'Empty conversation',
  messages: [],
};

// =============================================================================
// Stories
// =============================================================================

/**
 * Default open state with sample conversation.
 * Shows the dialog with all options available.
 */
export const Default: Story = {
  args: {
    isOpen: true,
    conversation: sampleConversation,
    onClose: () => console.log('Close clicked'),
    onExportComplete: filename => console.log('Export complete:', filename),
  },
};

/**
 * With a large conversation.
 * Shows estimated size for a longer conversation.
 */
export const LargeConversation: Story = {
  args: {
    isOpen: true,
    conversation: largeConversation,
    onClose: () => console.log('Close clicked'),
    onExportComplete: filename => console.log('Export complete:', filename),
  },
};

/**
 * With empty conversation.
 * Shows behavior when there are no messages.
 */
export const EmptyConversation: Story = {
  args: {
    isOpen: true,
    conversation: emptyConversation,
    onClose: () => console.log('Close clicked'),
    onExportComplete: filename => console.log('Export complete:', filename),
  },
};

/**
 * Without title.
 * Shows fallback for untitled conversations.
 */
export const NoTitle: Story = {
  args: {
    isOpen: true,
    conversation: {
      ...sampleConversation,
      title: '',
    },
    onClose: () => console.log('Close clicked'),
    onExportComplete: filename => console.log('Export complete:', filename),
  },
};

/**
 * Closed state (renders nothing).
 * Verifies component doesn't render when closed.
 */
export const Closed: Story = {
  args: {
    isOpen: false,
    conversation: sampleConversation,
    onClose: () => console.log('Close clicked'),
    onExportComplete: filename => console.log('Export complete:', filename),
  },
};
