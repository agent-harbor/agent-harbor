/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for UpgradeCTA.
 *
 * Renders the upgrade call-to-action card with various feature labels.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { UpgradeCTA } from './UpgradeCTA';

export default {
  title: 'Platform/UpgradeCTA',
  component: UpgradeCTA,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof UpgradeCTA>;

type Story = StoryObj<typeof UpgradeCTA>;

/** Default state with a generic feature label. */
export const Default: Story = {
  args: {
    featureLabel: 'Team Management',
  },
};

/** Billing feature variant. */
export const Billing: Story = {
  args: {
    featureLabel: 'Billing & Invoices',
  },
};

/** Teams feature variant. */
export const Teams: Story = {
  args: {
    featureLabel: 'Team Management',
  },
};

/** Auth feature variant. */
export const Auth: Story = {
  args: {
    featureLabel: 'Authentication',
  },
};

/** Managed Executors feature variant. */
export const ManagedExecutors: Story = {
  args: {
    featureLabel: 'Managed Executors',
  },
};
