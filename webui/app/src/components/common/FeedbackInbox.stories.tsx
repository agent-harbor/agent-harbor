/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FeedbackInbox.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FeedbackInbox, type FeedbackRequest } from './FeedbackInbox';

const mockRequests: FeedbackRequest[] = [
  {
    id: 'fb-1',
    taskId: 'task-1',
    taskName: 'Implement OAuth2',
    sessionName: 'Implementation (M1)',
    type: 'options',
    question: 'Which authentication method should we use for the API?',
    options: [
      { id: 'jwt', label: 'JWT with refresh tokens' },
      { id: 'session', label: 'Server-side sessions' },
      { id: 'oauth', label: 'OAuth2 with PKCE' },
    ],
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'fb-2',
    taskId: 'task-1',
    taskName: 'Implement OAuth2',
    sessionName: 'Supervisor (M1)',
    type: 'confirmation',
    question:
      'The security review found 2 medium-severity issues. Proceed with deployment to staging?',
    createdAt: '2026-04-24T11:15:00Z',
  },
  {
    id: 'fb-3',
    taskId: 'task-2',
    taskName: 'Refactor database layer',
    sessionName: 'Implementation (M2)',
    type: 'question',
    question:
      'Should we use connection pooling with PgBouncer or the built-in Postgres pool? The current load is ~200 concurrent connections.',
    createdAt: '2026-04-24T12:00:00Z',
  },
];

export default {
  title: 'Common/FeedbackInbox',
  component: FeedbackInbox,

  decorators: [
    (Story: () => any) => (
      <div class="flex justify-end p-8 bg-surface-page" style={{ 'min-height': '400px' }}>
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof FeedbackInbox>;

type Story = StoryObj<typeof FeedbackInbox>;

/** 3 pending requests — mix of types. */
export const WithRequests: Story = {
  args: {
    requests: mockRequests,
    onRespond: (id, resp) => console.log('Respond:', id, resp),
    onDismiss: id => console.log('Dismiss:', id),
  },
};

/** Request with media attachments on options. */
export const WithMediaAttachments: Story = {
  args: {
    requests: [
      {
        id: 'fb-media',
        taskId: 'task-3',
        taskName: 'Design dashboard layout',
        sessionName: 'Implementation (M1)',
        type: 'options',
        question: 'Which dashboard layout should we implement?',
        attachments: [
          {
            type: 'image' as const,
            src: 'https://placehold.co/300x100/1f2937/9ca3af?text=UX+Comparison+Chart',
            width: 300,
            height: 100,
            caption: 'UX metrics comparison',
          },
        ],
        options: [
          {
            id: 'sidebar',
            label: 'Option A: Sidebar Navigation',
            attachments: [
              {
                type: 'image' as const,
                src: 'https://placehold.co/280x180/1f2937/22d3ee?text=Sidebar+Layout',
                width: 280,
                height: 180,
                caption: 'Desktop view',
              },
            ],
          },
          {
            id: 'topnav',
            label: 'Option B: Top Navigation',
            attachments: [
              {
                type: 'image' as const,
                src: 'https://placehold.co/280x180/1f2937/facc15?text=Top+Nav+Layout',
                width: 280,
                height: 180,
                caption: 'Desktop view',
              },
            ],
          },
        ],
        createdAt: '2026-04-24T14:00:00Z',
      },
    ],
    onRespond: (id, resp) => console.log('Respond:', id, resp),
    onDismiss: id => console.log('Dismiss:', id),
  },
};

/** No pending requests. */
export const Empty: Story = {
  args: {
    requests: [],
    onRespond: () => {},
    onDismiss: () => {},
  },
};

/** Single confirmation request. */
export const SingleConfirmation: Story = {
  args: {
    requests: [mockRequests[1]!],
    onRespond: (id, resp) => console.log('Respond:', id, resp),
    onDismiss: () => {},
  },
};

/** Interactive — responding dismisses requests. */
export const Interactive: Story = {
  render: () => {
    const [requests, setRequests] = createSignal(mockRequests);

    return (
      <FeedbackInbox
        requests={requests()}
        onRespond={(id, resp) => {
          console.log('Responded:', id, resp);
          setRequests(prev => prev.filter(r => r.id !== id));
        }}
        onDismiss={id => {
          console.log('Dismissed:', id);
          setRequests(prev => prev.filter(r => r.id !== id));
        }}
      />
    );
  },
};
