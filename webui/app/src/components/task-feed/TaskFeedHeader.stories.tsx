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
 * Same as Default -- the status filter is interactive via the mock
 * context, so selecting a value in the dropdown will update the UI.
 *
 * Note: because the mock context starts with statusFilter = '', the
 * Status dropdown defaults to "All Sessions". Selecting a different
 * status in the Storybook canvas will update the control in real time.
 */
export const WithStatusFilter: Story = {};
