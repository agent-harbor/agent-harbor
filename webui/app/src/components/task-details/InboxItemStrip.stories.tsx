/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the task-details inbox strip (Inbox Prioritization
 * M5). Outside the app's inbox provider the strip shows what the session
 * record says: its priority control and chip, and its warmth chip; the
 * explanation line and the "2 of 5" position appear in the app, when the
 * session waits in the inbox.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { InboxItemStrip } from './InboxItemStrip';

const inMinutes = (minutes: number) => new Date(Date.now() + minutes * 60_000).toISOString();

export default {
  title: 'Components/Inbox/TaskDetailsStrip',
  component: InboxItemStrip,
  decorators: [
    (Story: () => any) => (
      <div class="w-[48rem] bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof InboxItemStrip>;

type Story = StoryObj<typeof InboxItemStrip>;

export const HighAndWarm: Story = {
  args: {
    sessionId: 'session-1',
    priority: 'high',
    cacheWarmth: { state: 'warm', confidence: 'exact', deadline: inMinutes(4) },
  },
};

export const NormalAndCold: Story = {
  args: {
    sessionId: 'session-2',
    priority: 'normal',
    cacheWarmth: { state: 'cold', confidence: 'estimated' },
  },
};
