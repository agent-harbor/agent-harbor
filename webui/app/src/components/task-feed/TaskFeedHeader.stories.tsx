/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for TaskFeedHeader.
 *
 * TaskFeedHeader relies on useSession() from SessionContext for filter
 * state and session data. StorybookProviders supplies a mock context
 * with empty session lists, so the Repo dropdown will only show "All".
 * The Status dropdown is fully functional with all status options.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { TaskFeedHeader } from './TaskFeedHeader';
import { StorybookProviders } from '../../stories/MockProviders';

export default {
  title: 'Components/TaskFeed/TaskFeedHeader',
  component: TaskFeedHeader,
  parameters: {
    layout: 'padded',
  },
  decorators: [
    (Story: () => any) => (
      <StorybookProviders>
        <div class="w-[800px] bg-surface-page">
          <Story />
        </div>
      </StorybookProviders>
    ),
  ],
} satisfies Meta<typeof TaskFeedHeader>;

type Story = StoryObj<typeof TaskFeedHeader>;

/**
 * Default state with both filters set to "All".
 *
 * The Repo dropdown only shows "All" because the mock SessionContext
 * provides an empty session list (no repos to extract).
 */
export const Default: Story = {};

/**
 * The status filter set to Running (DASH-5): the filter shows its active
 * look (a brand edge and tint) and the Running dot.
 */
export const WithStatusFilter: Story = {
  decorators: [
    (Story: () => any) => (
      <StorybookProviders statusFilter="running">
        <Story />
      </StorybookProviders>
    ),
  ],
};
