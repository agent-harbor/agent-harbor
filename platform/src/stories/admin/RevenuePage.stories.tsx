/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Admin Revenue Dashboard Page.
 *
 * Displays aggregate revenue metrics including MRR, customer counts,
 * revenue split between seats and executors, and breakdown by plan tier.
 * The component uses hardcoded mock data.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import RevenueDashboardRoute from '~/routes/admin/revenue';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Admin/RevenuePage',
  component: RevenueDashboardRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof RevenueDashboardRoute>;

type Story = StoryObj<typeof RevenueDashboardRoute>;

/**
 * Revenue dashboard with MRR metric card (including growth rate),
 * customer/executor counts, revenue split bars, and plan tier breakdown table.
 */
export const Default: Story = {};
