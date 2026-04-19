/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Subscription & Plan Management Page.
 *
 * Displays current plan info, seat usage, plan comparison cards,
 * and payment method management. The component uses hardcoded mock
 * data internally (team plan with 3/10 seats used).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import SubscriptionRoute from '~/routes/portal/subscription';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Portal/SubscriptionPage',
  component: SubscriptionRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof SubscriptionRoute>;

type Story = StoryObj<typeof SubscriptionRoute>;

/**
 * Default view showing team plan with seat usage bar,
 * plan comparison cards, and payment methods section.
 */
export const Default: Story = {};
