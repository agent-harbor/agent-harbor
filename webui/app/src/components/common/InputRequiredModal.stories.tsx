/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for InputRequiredModal and InputRequiredIndicator.
 */

import { createSignal, Show } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { InputRequiredModal, type InputRequiredItem } from './InputRequiredModal';
import { InputRequiredIndicator } from './InputRequiredIndicator';

// =============================================================================
// Mock Data
// =============================================================================

const mockItems: InputRequiredItem[] = [
  {
    request: {
      id: 'fb-blocked',
      taskId: 'task-1',
      taskName: 'Database Migration',
      sessionName: 'Implementation (M3)',
      type: 'confirmation',
      question:
        'This migration will drop the users_v1 table (2.3M rows). The data has been migrated to users_v2. Proceed with the destructive migration?',
      createdAt: '2026-04-24T14:00:00Z',
    },
    urgency: 'blocked',
    recentActivity: [
      { type: 'tool', summary: 'Ran: pg_dump users_v1 > backup.sql', timestamp: '13:55' },
      { type: 'tool', summary: 'Verified: all rows migrated to users_v2', timestamp: '13:57' },
      { type: 'thinking', summary: 'Checking foreign key dependencies...', timestamp: '13:58' },
      { type: 'tool', summary: 'Found 3 tables referencing users_v1', timestamp: '13:59' },
      { type: 'thinking', summary: 'All references updated. Ready to drop.', timestamp: '14:00' },
    ],
  },
  {
    request: {
      id: 'fb-options',
      taskId: 'task-2',
      taskName: 'OAuth2 Authentication',
      sessionName: 'Implementation (M1)',
      type: 'options',
      question: 'Which token storage strategy should we use for the client SDK?',
      options: [
        { id: 'httponly', label: 'HttpOnly cookies — most secure, requires same-origin' },
        { id: 'memory', label: 'In-memory tokens — secure but lost on refresh' },
        { id: 'localstorage', label: 'LocalStorage — persistent but XSS-vulnerable' },
      ],
      createdAt: '2026-04-24T13:30:00Z',
    },
    urgency: 'feedback',
    recentActivity: [
      { type: 'file_edit', summary: 'Created src/auth/token-store.ts', timestamp: '13:20' },
      { type: 'thinking', summary: 'Analyzing security trade-offs...', timestamp: '13:25' },
      { type: 'tool', summary: 'Reviewed OWASP token storage guidelines', timestamp: '13:28' },
    ],
  },
  {
    request: {
      id: 'fb-question',
      taskId: 'task-3',
      taskName: 'API Rate Limiting',
      sessionName: 'Supervisor',
      type: 'question',
      question:
        'The performance review found that the token bucket implementation handles 10K req/s but the target is 50K. Should we switch to a distributed rate limiter (Redis) or optimize the in-process implementation?',
      createdAt: '2026-04-24T12:00:00Z',
    },
    urgency: 'feedback',
    recentActivity: [
      { type: 'tool', summary: 'Benchmark: token_bucket_bench — 10,234 req/s', timestamp: '11:50' },
      { type: 'thinking', summary: 'Below target. Analyzing bottleneck...', timestamp: '11:55' },
      { type: 'tool', summary: 'Profile: lock contention in bucket.acquire()', timestamp: '11:58' },
    ],
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Common/InputRequiredModal',
  component: InputRequiredModal,

  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof InputRequiredModal>;

type Story = StoryObj<typeof InputRequiredModal>;

// =============================================================================
// Stories
// =============================================================================

/** Full modal with 3 items: 1 blocked + 2 feedback. */
export const ThreeItems: Story = {
  args: {
    items: mockItems,
    initialIndex: 0,
    isListening: true,
    onRespond: (id, resp) => console.log('Respond:', id, resp),
    onDismiss: id => console.log('Dismiss:', id),
    onClose: () => console.log('Close'),
    onViewDetails: id => console.log('View details:', id),
  },
};

/** Single blocked confirmation. */
export const SingleBlocked: Story = {
  args: {
    items: [mockItems[0]!],
    isListening: true,
    onRespond: (id, resp) => console.log('Respond:', id, resp),
    onDismiss: id => console.log('Dismiss:', id),
    onClose: () => console.log('Close'),
    onViewDetails: id => console.log('View details:', id),
  },
};

/** Feedback options question. */
export const FeedbackOptions: Story = {
  args: {
    items: [mockItems[1]!],
    onRespond: (id, resp) => console.log('Respond:', id, resp),
    onDismiss: id => console.log('Dismiss:', id),
    onClose: () => console.log('Close'),
    onViewDetails: id => console.log('View details:', id),
  },
};

/** Input Required Indicator — header bar button with watching toggle. */
export const Indicator: Story = {
  render: () => {
    const [watching, setWatching] = createSignal(false);
    const [modalOpen, setModalOpen] = createSignal(false);

    return (
      <div class="p-8 bg-surface-page flex items-center gap-4">
        <InputRequiredIndicator
          blockedCount={1}
          feedbackCount={2}
          isWatching={watching()}
          onToggleWatching={() => setWatching(v => !v)}
          onOpenModal={() => setModalOpen(true)}
        />
        <span class="text-xs text-muted">
          Watching: {watching() ? 'ON' : 'OFF'} | Modal: {modalOpen() ? 'OPEN' : 'closed'}
        </span>
      </div>
    );
  },
};

/** Interactive — responding advances to next item. */
export const Interactive: Story = {
  render: () => {
    const [items, setItems] = createSignal(mockItems);
    const [open, setOpen] = createSignal(true);

    return (
      <div class="bg-surface-page" style={{ 'min-height': '600px' }}>
        <Show when={open() && items().length > 0}>
          <InputRequiredModal
            items={items()}
            isListening={true}
            onRespond={(id, resp) => {
              console.log('Responded:', id, resp);
              setItems(prev => prev.filter(i => i.request.id !== id));
            }}
            onDismiss={id => {
              console.log('Dismissed:', id);
              setItems(prev => prev.filter(i => i.request.id !== id));
            }}
            onClose={() => setOpen(false)}
            onViewDetails={id => console.log('View:', id)}
          />
        </Show>
        <Show when={!open() || items().length === 0}>
          <div class="flex items-center justify-center h-64 text-sm text-muted">
            {items().length === 0 ? 'All input addressed!' : 'Modal closed'}
          </div>
        </Show>
      </div>
    );
  },
};
