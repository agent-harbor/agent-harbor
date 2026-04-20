/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for NotificationPanel.
 *
 * Demonstrates the manager agent notification drawer with various states.
 *
 * States covered:
 * - Default: mix of read/unread notifications across dates
 * - WithUnread: all notifications unread
 * - Empty: no notifications
 * - MixedTypes: one of each notification type
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { ManagerNotification } from '@agent-harbor/rest-client';
import { NotificationPanel } from './NotificationPanel';

// =============================================================================
// Fixtures
// =============================================================================

const heartbeat: ManagerNotification = {
  id: 'n-1',
  type: 'heartbeat',
  title: 'Agent heartbeat',
  message: 'All 3 agents running normally. CPU usage at 45%, memory at 62%.',
  severity: 'info',
  createdAt: '2026-04-16T11:30:00Z',
  read: true,
};

const decision: ManagerNotification = {
  id: 'n-2',
  sessionId: 'sess-abc',
  type: 'decision',
  title: 'Architecture decision made',
  message:
    'Agent chose to use WebSocket for real-time communication instead of polling. See session for details.',
  severity: 'info',
  createdAt: '2026-04-16T10:15:00Z',
  read: false,
};

const alert: ManagerNotification = {
  id: 'n-3',
  sessionId: 'sess-def',
  type: 'alert',
  title: 'High token usage',
  message:
    'Session sess-def has consumed 85% of the token budget. Consider reviewing the task scope.',
  severity: 'warning',
  createdAt: '2026-04-16T09:00:00Z',
  read: false,
};

const completion: ManagerNotification = {
  id: 'n-4',
  sessionId: 'sess-ghi',
  type: 'completion',
  title: 'Task completed successfully',
  message:
    'Auth module refactoring completed. 12 files modified, all tests passing. PR #47 created.',
  severity: 'info',
  createdAt: '2026-04-15T16:30:00Z',
  read: true,
};

const issue: ManagerNotification = {
  id: 'n-5',
  sessionId: 'sess-jkl',
  type: 'issue',
  title: 'Build failure detected',
  message:
    'CI pipeline failed on step "cargo test". 2 test failures in auth module. Agent is investigating.',
  severity: 'error',
  createdAt: '2026-04-15T14:00:00Z',
  read: false,
};

const olderHeartbeat: ManagerNotification = {
  id: 'n-6',
  type: 'heartbeat',
  title: 'Daily summary',
  message: '5 tasks completed, 2 in progress. Average completion time: 23 minutes.',
  severity: 'info',
  createdAt: '2026-04-10T18:00:00Z',
  read: true,
};

const allNotifications: ManagerNotification[] = [
  heartbeat,
  decision,
  alert,
  completion,
  issue,
  olderHeartbeat,
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Layout/NotificationPanel',
  component: NotificationPanel,

  decorators: [
    (Story: () => any) => (
      <div class="relative h-[700px] w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'fullscreen',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof NotificationPanel>;

type Story = StoryObj<typeof NotificationPanel>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Default state with a mix of read and unread notifications
 * across Today, Yesterday, and Older groups.
 */
export const Default: Story = {
  args: {
    isOpen: true,
    notifications: allNotifications,
    onNotificationClick: n => console.log('Clicked:', n.title),
    onMarkAllRead: () => console.log('Mark all read'),
    onClose: () => console.log('Close'),
  },
};

/**
 * All notifications are unread.
 */
export const WithUnread: Story = {
  args: {
    isOpen: true,
    notifications: allNotifications.map(n => ({ ...n, read: false })),
    onNotificationClick: n => console.log('Clicked:', n.title),
    onMarkAllRead: () => console.log('Mark all read'),
    onClose: () => console.log('Close'),
  },
};

/**
 * No notifications.
 */
export const Empty: Story = {
  args: {
    isOpen: true,
    notifications: [],
    onClose: () => console.log('Close'),
  },
};

/**
 * One notification of each type, all unread.
 */
export const MixedTypes: Story = {
  args: {
    isOpen: true,
    notifications: [
      { ...heartbeat, read: false, createdAt: '2026-04-16T11:55:00Z' },
      { ...decision, createdAt: '2026-04-16T11:50:00Z' },
      { ...alert, createdAt: '2026-04-16T11:45:00Z' },
      { ...completion, read: false, createdAt: '2026-04-16T11:40:00Z' },
      { ...issue, createdAt: '2026-04-16T11:35:00Z' },
    ],
    onNotificationClick: n => console.log('Clicked:', n.title),
    onMarkAllRead: () => console.log('Mark all read'),
    onClose: () => console.log('Close'),
  },
};
