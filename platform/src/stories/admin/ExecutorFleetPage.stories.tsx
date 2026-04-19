/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Admin Executor Fleet Page.
 *
 * Displays the full fleet of managed executors across all organizations
 * with filtering by status and machine class, plus summary statistics.
 * The component uses hardcoded mock data with 5 executors in mixed statuses.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import ExecutorFleetRoute from '~/routes/admin/executors';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Admin/ExecutorFleetPage',
  component: ExecutorFleetRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof ExecutorFleetRoute>;

type Story = StoryObj<typeof ExecutorFleetRoute>;

/**
 * Fleet overview with mixed statuses (running, provisioning, stopped).
 * Shows summary stats, filter dropdowns, and the fleet table.
 */
export const Default: Story = {};
