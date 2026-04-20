/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ChannelSettings.
 *
 * Demonstrates the notification channel management table.
 *
 * States covered:
 * - Default: 3 channels in various states
 * - AllDisconnected: all channels disconnected
 * - Empty: no channels configured
 * - TestSuccess: showing a test success feedback message
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { NotificationChannel } from '@agent-harbor/rest-client';
import { ChannelSettings } from './ChannelSettings';

// =============================================================================
// Fixtures
// =============================================================================

const slackChannel: NotificationChannel = {
  id: 'ch-1',
  type: 'slack',
  name: '#engineering-alerts',
  enabled: true,
  config: {
    webhookUrl: 'https://hooks.slack.com/services/T00/B00/xxxx',
    channel: '#engineering-alerts',
  },
  lastUsed: '2026-04-16T10:30:00Z',
  status: 'connected',
};

const emailChannel: NotificationChannel = {
  id: 'ch-2',
  type: 'email',
  name: 'Team notifications',
  enabled: true,
  config: { address: 'team@agent-harbor.com' },
  lastUsed: '2026-04-15T14:00:00Z',
  status: 'connected',
};

const webhookChannel: NotificationChannel = {
  id: 'ch-3',
  type: 'webhook',
  name: 'PagerDuty integration',
  enabled: false,
  config: { url: 'https://events.pagerduty.com/v2/enqueue' },
  status: 'disconnected',
};

const desktopChannel: NotificationChannel = {
  id: 'ch-4',
  type: 'desktop',
  name: 'Browser notifications',
  enabled: true,
  config: {},
  lastUsed: '2026-04-16T11:45:00Z',
  status: 'connected',
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/Portal/ChannelSettings',
  component: ChannelSettings,

  decorators: [
    (Story: () => any) => (
      <div class="mx-auto max-w-4xl p-6 bg-surface-page rounded-xl border border-default">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'padded',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof ChannelSettings>;

type Story = StoryObj<typeof ChannelSettings>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Default state with 3 channels: Slack (connected), Email (connected),
 * Webhook (disconnected/disabled).
 */
export const Default: Story = {
  args: {
    channels: [slackChannel, emailChannel, webhookChannel],
    onToggleChannel: (ch, enabled) => console.log('Toggle:', ch.name, enabled),
    onTestChannel: ch => console.log('Test:', ch.name),
    onDeleteChannel: ch => console.log('Delete:', ch.name),
    onAddChannel: type => console.log('Add:', type),
  },
};

/**
 * All channels are disconnected.
 */
export const AllDisconnected: Story = {
  args: {
    channels: [slackChannel, emailChannel, webhookChannel, desktopChannel].map(ch => ({
      ...ch,
      status: 'disconnected' as const,
      enabled: false,
    })),
    onToggleChannel: (ch, enabled) => console.log('Toggle:', ch.name, enabled),
    onTestChannel: ch => console.log('Test:', ch.name),
    onDeleteChannel: ch => console.log('Delete:', ch.name),
    onAddChannel: type => console.log('Add:', type),
  },
};

/**
 * No channels configured.
 */
export const Empty: Story = {
  args: {
    channels: [],
    onAddChannel: type => console.log('Add:', type),
  },
};

/**
 * Shows a successful test result banner.
 */
export const TestSuccess: Story = {
  args: {
    channels: [slackChannel, emailChannel, webhookChannel],
    testResult: {
      channelId: 'ch-1',
      success: true,
      message: 'Message delivered to #engineering-alerts',
    },
    onToggleChannel: (ch, enabled) => console.log('Toggle:', ch.name, enabled),
    onTestChannel: ch => console.log('Test:', ch.name),
    onDeleteChannel: ch => console.log('Delete:', ch.name),
    onAddChannel: type => console.log('Add:', type),
  },
};
