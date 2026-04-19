/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Usage Dashboard Page.
 *
 * Two-tab layout (Control Plane, Executors) with date range filtering,
 * stats cards, and CSV export. The component uses hardcoded mock data
 * with randomly generated usage data points.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import PortalUsagePage from '~/routes/portal/usage';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Portal/UsagePage',
  component: PortalUsagePage,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof PortalUsagePage>;

type Story = StoryObj<typeof PortalUsagePage>;

/**
 * Control Plane tab with seat usage data, stats cards,
 * and the seat usage bar chart (default view).
 */
export const Default: Story = {};
