/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Managed Executors Page.
 *
 * Two-tab layout (Active Executors, History) with provision modal.
 * The component uses hardcoded mock data with executors in various
 * statuses: running, provisioning, stopped, and terminated.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import ExecutorsRoute from '~/routes/portal/executors';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Portal/ExecutorsPage',
  component: ExecutorsRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof ExecutorsRoute>;

type Story = StoryObj<typeof ExecutorsRoute>;

/**
 * Active executors tab with mixed statuses (running, provisioning, stopped).
 * Shows name, machine class, OS, region, status badge, uptime, and cost.
 */
export const Default: Story = {};
