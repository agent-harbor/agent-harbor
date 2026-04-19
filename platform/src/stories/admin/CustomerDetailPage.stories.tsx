/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Admin Customer Detail Page.
 *
 * Shows organization info, members, subscription details, recent invoices,
 * and admin actions (suspend/unsuspend) for a specific customer.
 * The component uses hardcoded mock data for Acme Corp.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import CustomerDetailsRoute from '~/routes/admin/customers/[orgId]';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Admin/CustomerDetailPage',
  component: CustomerDetailsRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof CustomerDetailsRoute>;

type Story = StoryObj<typeof CustomerDetailsRoute>;

/**
 * Full customer detail view with org info card, members table,
 * subscription section, and recent invoices table.
 */
export const Default: Story = {};
