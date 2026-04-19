/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Admin Customer Management Page.
 *
 * Displays a filterable, sortable table of all customer organizations
 * with plan, seats, MRR, executor spend, and status columns.
 * The component uses hardcoded mock data with 4 sample organizations.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import CustomersIndexRoute from '~/routes/admin/customers/index';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Admin/CustomersPage',
  component: CustomersIndexRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof CustomersIndexRoute>;

type Story = StoryObj<typeof CustomersIndexRoute>;

/**
 * Customer list with sample data (4 orgs across free, team, enterprise plans).
 * Includes search input and plan filter dropdown.
 */
export const Default: Story = {};
