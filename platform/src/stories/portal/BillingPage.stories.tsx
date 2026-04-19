/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Billing & Invoices Page.
 *
 * Displays current period charges summary, payment methods,
 * and invoice history. The component uses hardcoded mock data
 * internally with sample invoices and payment methods.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import BillingRoute from '~/routes/portal/billing';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Portal/BillingPage',
  component: BillingRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof BillingRoute>;

type Story = StoryObj<typeof BillingRoute>;

/**
 * Default view with current period summary (seat + executor charges),
 * two payment methods, and three invoices in history.
 */
export const Default: Story = {};
